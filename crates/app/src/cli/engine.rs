use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;
use engine::{
    MatchOutcome, PublicTutorCard, SeekerConstraints, TutorConstraints, evaluate_match,
    project_public_card,
};
use serde::Deserialize;

#[derive(Debug, Args)]
pub struct EngineArgs {
    /// Print the banded PublicTutorCard instead of evaluating the match.
    #[arg(long)]
    pub public_card: bool,
    /// Path to a JSON fixture containing `seeker` and `tutor` constraints.
    pub fixture: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairFixture {
    pub seeker: SeekerConstraints,
    pub tutor: TutorConstraints,
}

pub fn load_pair(path: &Path) -> Result<PairFixture, String> {
    let text = fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))?;
    serde_json::from_str(&text).map_err(|err| format!("{}: {err}", path.display()))
}

pub fn evaluate_pair(pair: &PairFixture) -> Result<MatchOutcome, String> {
    evaluate_match(&pair.seeker, &pair.tutor).map_err(|err| err.to_string())
}

pub fn public_card(pair: &PairFixture) -> PublicTutorCard {
    project_public_card(&pair.tutor)
}

pub fn run(args: &EngineArgs) -> ExitCode {
    let result = load_pair(&args.fixture).and_then(|pair| {
        if args.public_card {
            serde_json::to_string_pretty(&public_card(&pair)).map_err(|err| err.to_string())
        } else {
            let outcome = evaluate_pair(&pair)?;
            serde_json::to_string_pretty(&outcome).map_err(|err| err.to_string())
        }
    });
    match result {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("tutor-agent engine: {err}");
            ExitCode::FAILURE
        }
    }
}
