//! nl-provision: declarative infrastructure provisioning on Novae Linguae
//! (evolution/gcp-provisioning-poc). The language-level checks stay in `nl-validator`
//! (`check-plan` and the world-state vocabulary); this binary holds the provisioning mechanism
//! built on them.
//!
//!   nl-provision plan --input <steps.json> [--wait-absent] [--out <plan.json>]
//!   nl-provision run-plan --plan <plan.json> --records <dir> [--grant …] [--secret NAME=V] [--out <report.json>]
//!   nl-provision provision --needs <needs_…> --plate <plate_…> --instance <inst_…> --records <dir> [--grant …] [--secret …]
//!   nl-provision scrub --receipt <rcpt_…> --records <dir> [--grant …] [--secret …]
//!   nl-provision audit --receipt <rcpt_…> --records <dir> [--grant …] [--secret …]

use anyhow::Result;
use clap::{Parser, Subcommand};
use nl_validator::provision::{command, kitchen, planner};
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
    /// Provision an environment from exactly three content addresses (R13): coverage, the
    /// instance check, expansion, the plan, check-plan, the kitchen, the receipt. The plan and the
    /// receipt are written into the records directory (published locally). Stops by name before
    /// any effect if anything does not resolve, cover or check.
    Provision {
        #[arg(long)]
        needs: String,
        #[arg(long)]
        plate: String,
        #[arg(long)]
        instance: String,
        #[command(flatten)]
        world: WorldArgs,
    },
    /// Tear down what a provisioning receipt records (R19–R20), in reverse dependency order, each
    /// delete followed by a wait until absent; writes a scrub (or partial-scrub) receipt that
    /// supersedes it. Re-running against the same receipt is legal: what is already gone is skipped.
    Scrub {
        #[arg(long)]
        receipt: String,
        #[command(flatten)]
        world: WorldArgs,
    },
    /// Probe every resource a provisioning receipt recorded: CLEAN when every one is absent.
    Audit {
        #[arg(long)]
        receipt: String,
        #[command(flatten)]
        world: WorldArgs,
    },
}

#[derive(clap::Args)]
struct WorldArgs {
    /// Directory of records + bodies (the local commons view); receipts and plans are written here.
    #[arg(long)]
    records: PathBuf,
    /// Grant an effect (e.g. `net.write@127.0.0.1`), repeatable.
    #[arg(long = "grant")]
    grants: Vec<String>,
    /// An operator secret (`NAME=VALUE`) for `{{secret:NAME}}` placeholders, repeatable.
    #[arg(long = "secret")]
    secrets: Vec<String>,
}

/// Run `f` against the live world: the evaluator under the grants and secrets, the wall clock.
fn with_world<T>(lib: &command::Library, w: &WorldArgs, f: impl FnOnce(&mut command::Env) -> Result<T>) -> Result<T> {
    let operator = parse_secrets(&w.secrets)?;
    nl_validator::set_resolver(lib.bodies.clone());
    let grants = w.grants.clone();
    let mut call = |body: &serde_json::Value, args: &[serde_json::Value], run_secrets: &[(String, String)]| -> Result<serde_json::Value> {
        nl_validator::set_effect_grants(grants.iter().cloned());
        nl_validator::set_effect_secrets(operator.iter().cloned().chain(run_secrets.iter().cloned()));
        let r = nl_validator::eval_body(body, args);
        nl_validator::clear_effects();
        r
    };
    let mut sleep = |n: u64| std::thread::sleep(std::time::Duration::from_secs(n));
    let mut secret = kitchen::os_secret;
    let mut now = command::utc_now;
    let mut env = command::Env { world: kitchen::World { call: &mut call, sleep: &mut sleep, secret: &mut secret }, now: &mut now };
    let r = f(&mut env);
    nl_validator::clear_resolver();
    r
}

fn publish(dir: &std::path::Path, name: &str, v: &serde_json::Value) -> Result<()> {
    std::fs::write(dir.join(name), serde_json::to_string_pretty(v)? + "\n")?;
    Ok(())
}

fn finish(o: command::Outcome, w: &WorldArgs, stem: &str) -> Result<()> {
    for l in &o.lines {
        println!("{l}");
    }
    // File names carry a short prefix of the record's own address, so reruns never overwrite.
    let short = |v: &serde_json::Value| v["hash"].as_str().and_then(|h| h.split_once('_')).map(|(_, x)| x[..8].to_string()).unwrap_or_default();
    if o.plan.get("steps").is_some() {
        publish(&w.records, &format!("plan-{stem}-{}.json", short(&o.plan)), &o.plan)?;
    }
    let name = format!("receipt-{stem}-{}.json", short(&o.receipt));
    publish(&w.records, &name, &o.receipt)?;
    println!("published  {} -> {}", o.receipt["hash"].as_str().unwrap_or(""), w.records.join(name).display());
    if o.ok { Ok(()) } else { Err(anyhow::anyhow!("the run did not complete — see the receipt")) }
}

fn stem(lib: &command::Library, inst_or_receipt: &str, suffix: &str) -> String {
    let v = lib.all.get(inst_or_receipt).cloned().unwrap_or_default();
    let lineage = v.get("lineage").and_then(|l| l.as_str()).unwrap_or("env").replace('/', "-");
    let g = v.get("generation").and_then(|g| g.as_i64()).unwrap_or(0);
    format!("{lineage}-g{g}{suffix}")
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
    let r = kitchen::run_plan(plan, records, bodies, false, &mut world);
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
        Commands::Provision { needs, plate, instance, world } => {
            let lib = command::Library::load(&world.records)?;
            let o = with_world(&lib, &world, |env| command::provision(&lib, &needs, &plate, &instance, env))?;
            finish(o, &world, &stem(&lib, &instance, ""))
        }
        Commands::Scrub { receipt, world } => {
            let lib = command::Library::load(&world.records)?;
            let o = with_world(&lib, &world, |env| command::scrub(&lib, &receipt, env))?;
            finish(o, &world, &stem(&lib, &receipt, "-scrub"))
        }
        Commands::Audit { receipt, world } => {
            let lib = command::Library::load(&world.records)?;
            let (lines, leftovers) = with_world(&lib, &world, |env| command::audit(&lib, &receipt, env))?;
            for l in &lines {
                println!("{l}");
            }
            if leftovers.is_empty() {
                println!("CLEAN        every resource the receipt recorded is absent");
                Ok(())
            } else {
                Err(anyhow::anyhow!("LEFTOVER     {} resource(s) still stand: {}", leftovers.len(), leftovers.join("; ")))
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
