//! nl-provision: declarative infrastructure provisioning on Novae Linguae
//! (evolution/gcp-provisioning-poc). The language-level checks stay in `nl-validator`
//! (`check-plan` and the world-state vocabulary); this binary holds the provisioning mechanism
//! built on them.
//!
//!   nl-provision plan --input <steps.json> [--wait-absent] [--out <plan.json>]

use anyhow::Result;
use clap::{Parser, Subcommand};
use nl_validator::provision::planner;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "nl-provision", about = "Declarative infrastructure provisioning on Novae Linguae")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Derive a plan (waves, wait steps, assumptions) from steps with grounded world refinements
    /// (proposal 02). Deterministic: the same input gives the same `plan_` address. The plan is
    /// NOT a verdict — grade it with `nl-validator check-plan`.
    Plan {
        /// `{steps: [{label, target, args, refinements, outputs?}], readiness: [...], edges?: [[from, to]]}`.
        #[arg(long)]
        input: PathBuf,
        /// Scrub mode: follow every delete with a wait until absent.
        #[arg(long)]
        wait_absent: bool,
        /// Write the plan artifact here (default: print it).
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

fn run() -> Result<()> {
    match Cli::parse().command {
        Commands::Plan { input, wait_absent, out } => {
            let v = nl_validator::read_json(&input)?;
            let planned = planner::plan(&planner::PlanInput::from_json(&v, wait_absent)?)?;
            for l in &planned.lines {
                eprintln!("{l}");
            }
            let plan = planner::with_hash(planned.plan)?;
            let text = serde_json::to_string_pretty(&plan)?;
            match out {
                Some(p) => {
                    std::fs::write(&p, text + "\n")?;
                    println!("{}  -> {}", plan["hash"].as_str().unwrap_or(""), p.display());
                }
                None => println!("{text}"),
            }
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}
