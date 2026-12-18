use askama::Template;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use engine::{
    DiscoveryQuery, GoalTrack, Modality, NARROWEST_FEE_BAND, PUBLISHED_WEIGHTS, RankingWeights,
    TutorArchetype, VerificationBadge,
};
use sqlx::PgPool;

use crate::directory::DirectoryStore;
use crate::http::pay::format_won;

#[derive(Clone)]
pub struct DirectoryWebState {
    pub pool: PgPool,
    pub public_origin: String,
}

pub fn routes(state: DirectoryWebState) -> Router {
    Router::new()
        .route("/", get(start_page))
        .route("/connect", get(connect_guide_page))
        .route("/method", get(method_page))
        .with_state(state)
}

struct SampleCardView {
    archetype_label: &'static str,
    open_edu_affiliated: bool,
    badge_label: &'static str,
    fee_band_label: String,
    modality_label: &'static str,
    tracks_label: String,
}

#[derive(Template)]
#[template(path = "start.html")]
struct StartPage {
    active_tutor_count: usize,
    sample_cards: Vec<SampleCardView>,
}

#[derive(Template)]
#[template(path = "connect_guide.html")]
struct ConnectGuidePage {
    public_origin: String,
}

#[derive(Template)]
#[template(path = "method.html")]
struct MethodPage {
    weights: RankingWeights,
    narrowest_band_display: String,
    max_total_score: u16,
}

fn render_html(page: impl Template, status: StatusCode) -> Response {
    match page.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(err) => {
            tracing::error!(error = %err, "web template render failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn start_page(State(state): State<DirectoryWebState>) -> Response {
    let store = DirectoryStore::new(state.pool);
    let (active_tutor_count, sample_cards) = match store
        .search_tutors(&DiscoveryQuery::default(), 3, None)
        .await
    {
        Ok(page) => {
            let cards = page
                .candidates
                .into_iter()
                .map(|c| SampleCardView {
                    archetype_label: tutor_archetype_label(c.card.tutor_archetype),
                    open_edu_affiliated: c.card.open_edu_affiliated,
                    badge_label: badge_label(c.verification_badge),
                    fee_band_label: format!(
                        "{} ~ {}",
                        format_won(c.card.fee_band.min_won.get()),
                        format_won(c.card.fee_band.max_won.get())
                    ),
                    modality_label: modality_label(c.card.modality),
                    tracks_label: c
                        .card
                        .supported_tracks
                        .iter()
                        .take(3)
                        .map(|t| goal_track_label(*t))
                        .collect::<Vec<_>>()
                        .join(" · "),
                })
                .collect();
            (page.total_matched, cards)
        }
        Err(_) => (0, Vec::new()),
    };

    render_html(
        StartPage {
            active_tutor_count,
            sample_cards,
        },
        StatusCode::OK,
    )
}

async fn connect_guide_page(State(state): State<DirectoryWebState>) -> Response {
    render_html(
        ConnectGuidePage {
            public_origin: state.public_origin,
        },
        StatusCode::OK,
    )
}

async fn method_page() -> Response {
    let w = PUBLISHED_WEIGHTS;
    let max_total_score = w.goal_track_supported
        + w.goal_track_archetype_primary
        + w.learner_archetype_strong
        + w.modality_exact
        + w.district_exact
        + w.fee_strong_overlap
        + w.density_wide
        + w.verification_verified;

    render_html(
        MethodPage {
            weights: w,
            narrowest_band_display: format_won(NARROWEST_FEE_BAND),
            max_total_score,
        },
        StatusCode::OK,
    )
}

fn tutor_archetype_label(kind: TutorArchetype) -> &'static str {
    match kind {
        TutorArchetype::TypeAWarm => "Type A · 따뜻한 발화 촉진",
        TutorArchetype::TypeBAcademic => "Type B · 논리·체계 중심",
        TutorArchetype::TypeCMentoring => "Type C · 밀착 멘토링",
    }
}

fn badge_label(badge: VerificationBadge) -> &'static str {
    match badge {
        VerificationBadge::Verified => "간편인증 검증",
        VerificationBadge::SelfDeclared => "자가 입력",
    }
}

fn modality_label(modality: Modality) -> &'static str {
    match modality {
        Modality::Online => "온라인 1:1",
        Modality::InPerson => "대면 1:1",
        Modality::Hybrid => "온·오프라인 병행",
    }
}

fn goal_track_label(track: GoalTrack) -> &'static str {
    match track {
        GoalTrack::FluencyFirst => "유창성",
        GoalTrack::AcademicLearner => "아카데믹",
        GoalTrack::Balanced => "밸런스",
        GoalTrack::DaechiLevelTest => "대치 레벨테스트",
        GoalTrack::BusinessConversation => "비즈니스 회화",
        GoalTrack::Presentation => "영어 프레젠테이션",
        GoalTrack::ToeicSpeaking => "TOEIC Speaking",
        GoalTrack::Opic => "OPIC",
    }
}
