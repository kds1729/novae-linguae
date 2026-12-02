//! nl-provision: declarative infrastructure provisioning on Novae Linguae
//! (evolution/gcp-provisioning-poc). The language-level checks stay in `nl-validator`
//! (`check-plan` and the world-state vocabulary); this binary holds the provisioning mechanism
//! built on them.
//!
//!   nl-provision plan --input <steps.json> [--wait-absent] [--out <plan.json>]
//!   nl-provision run-plan --plan <plan.json> --records <dir> [--grant …] [--secret NAME=V] [--out <report.json>]

use anyhow::Result;
use clap::{Parser, Subcommand};
use nl_validator::provision::{kitchen, planner};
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
    /// Execute a plan (the kitchen): refuses anything but a PLAN-SOUND plan with no
    /// assumptions, then runs it wave by wave — operations through the effect boundary, wait
    /// steps as paced polls with a limit. The first failure stops the run, by name.
    RunPlan {
        #[arg(long)]
        plan: PathBuf,
        /// Directory of records + bodies (the local commons view).
        #[arg(long)]
        records: PathBuf,
        /// Grant an effect (e.g. `net.write@127.0.0.1`), repeatable.
        #[arg(long = "grant")]
        grants: Vec<String>,
        /// An operator secret (`NAME=VALUE`) for `{{secret:NAME}}` placeholders, repeatable.
        #[arg(long = "secret")]
        secrets: Vec<String>,
        /// Write the run report (per-step status and outputs; never a secret) here.
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

fn parse_secrets(flags: &[String]) -> Result<Vec<(String, String)>> {
    flags
        .iter()
        .map(|s| s.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).ok_or_else(|| anyhow::anyhow!("--secret expects NAME=VALUE")))
        .collect()
}

/// Run a plan against the real world: the evaluator, the effect boundary, the wall clock.
pub fn run_plan_live(
    plan: &serde_json::Value,
    records: &std::collections::HashMap<String, serde_json::Value>,
    bodies: &std::collections::HashMap<String, serde_json::Value>,
    grants: &[String],
    operator_secrets: &[(String, String)],
) -> Result<kitchen::RunReport> {
    nl_validator::set_resolver(bodies.clone());
    let mut call = |body: &serde_json::Value, args: &[serde_json::Value], run_secrets: &[(String, String)]| -> Result<serde_json::Value> {
        nl_validator::set_effect_grants(grants.iter().cloned());
        nl_validator::set_effect_secrets(operator_secrets.iter().cloned().chain(run_secrets.iter().cloned()));
        let r = nl_validator::eval_body(body, args);
        nl_validator::clear_effects();
        r
    };
    let mut sleep = |n: u64| std::thread::sleep(std::time::Duration::from_secs(n));
    let mut secret = kitchen::os_secret;
    let mut world = kitchen::World { call: &mut call, sleep: &mut sleep, secret: &mut secret };
    let r = kitchen::run_plan(plan, records, bodies, &mut world);
    nl_validator::clear_resolver();
    r
}

fn report_json(rep: &kitchen::RunReport) -> serde_json::Value {
    serde_json::json!({
        "ok": rep.ok(),
        "steps": rep.steps.iter().map(|s| serde_json::json!({
            "index": s.index, "label": s.label,
            "status": match &s.status { kitchen::StepStatus::Done => "done", kitchen::StepStatus::Failed(_) => "failed", kitchen::StepStatus::NotStarted => "not-started" },
            "detail": s.detail })).collect::<Vec<_>>(),
        "outputs": rep.outputs,
    })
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
        Commands::RunPlan { plan, records, grants, secrets, out } => {
            let plan = nl_validator::read_json(&plan)?;
            let (recs, bodies) = (nl_validator::build_record_map(&records)?, nl_validator::build_link_map(&records)?);
            let rep = run_plan_live(&plan, &recs, &bodies, &grants, &parse_secrets(&secrets)?)?;
            for s in &rep.steps {
                let st = match &s.status { kitchen::StepStatus::Done => "done", kitchen::StepStatus::Failed(_) => "FAILED", kitchen::StepStatus::NotStarted => "not-started" };
                println!("{:<12} {:<48} {}", st, s.label, s.detail);
            }
            if let Some(p) = out {
                std::fs::write(&p, serde_json::to_string_pretty(&report_json(&rep))? + "\n")?;
            }
            match rep.first_failure() {
                None => {
                    println!("RAN          every step done");
                    Ok(())
                }
                Some(f) => Err(anyhow::anyhow!("STOPPED      {}", f.detail)),
            }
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
