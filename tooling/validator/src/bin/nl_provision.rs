//! nl-provision: declarative infrastructure provisioning on Novae Linguae
//! (evolution/gcp-provisioning-poc). The language-level checks stay in `nl-validator`
//! (`check-plan` and the world-state vocabulary); this binary holds the provisioning mechanism
//! built on them.
//!
//!   nl-provision plan --input <steps.json> [--wait-absent] [--out <plan.json>]
//!   nl-provision run-plan --plan <plan.json> --records <dir> [--grant …] [--secret NAME=V] [--out <report.json>]
//!   nl-provision provision --needs <needs_…> --plate <plate_…> --instance <inst_…> --records <dir> [--dry-run] [world]
//!   nl-provision scrub --receipt <rcpt_…> --records <dir> (--confirm <lineage> | --dry-run) [--keep <serving>…] [world]
//!   nl-provision audit --receipt <rcpt_…> --records <dir> [world]
//!
//!   world: [--grant …] [--secret NAME=V] [--parallel N] [--progress <file.jsonl>]
//!
//! Credentials an instance names (`"credentials": {"Bearer": {"source": "google-adc"}}`) are
//! fetched by the run itself, before the first step and then before every call. Each step's start
//! and end is printed to stderr as it happens (and appended to `--progress` as JSON lines). Ctrl-C
//! stops new steps from starting and still writes the receipt; a second Ctrl-C exits at once.

use anyhow::Result;
use clap::{Parser, Subcommand};
use nl_validator::provision::{command, credentials, kitchen, planner};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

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
        /// Provision mode: a final wait until ready after every create no later step waits on.
        #[arg(long)]
        wait_ready_all: bool,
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
        /// Plan, check and observe; list what would run; no effect and no receipt.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        world: WorldArgs,
    },
    /// Tear down what a provisioning receipt records (R19–R20), in reverse dependency order, each
    /// delete followed by a wait until absent; writes a scrub (or partial-scrub) receipt that
    /// supersedes it. Re-running against the same receipt is legal: what is already gone is skipped.
    Scrub {
        #[arg(long)]
        receipt: String,
        /// The receipt's lineage, typed out: deleting is protected. Not needed with --dry-run.
        #[arg(long)]
        confirm: Option<String>,
        /// Leave this serving standing (repeatable); a delete that still depends on it is refused.
        #[arg(long = "keep")]
        keep: Vec<String>,
        /// Plan, check and observe; list what would be deleted; no effect and no receipt.
        #[arg(long)]
        dry_run: bool,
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
    /// How many independent steps may run at the same time (steps of one wave).
    #[arg(long, default_value_t = 1)]
    parallel: usize,
    /// Append every step's start and end here, one JSON object per line, as it happens.
    #[arg(long)]
    progress: Option<PathBuf>,
}

/// Set by the first Ctrl-C (or SIGTERM): no new step starts, waits end, the receipt is written.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn on_signal(_: libc::c_int) {
    // A second signal means "now": exit without the receipt.
    if INTERRUPTED.swap(true, Ordering::SeqCst) {
        unsafe { libc::_exit(130) };
    }
}

fn install_interrupt_handler() {
    #[cfg(unix)]
    unsafe {
        let h = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGINT, h);
        libc::signal(libc::SIGTERM, h);
    }
}

/// The credential sources the instance behind `inst_or_receipt` names (a receipt leads to its
/// instance). A name supplied both ways is refused: one source per credential.
fn credentials_for(lib: &command::Library, inst_or_receipt: &str, w: &WorldArgs) -> Result<Vec<(String, Box<dyn credentials::Source>)>> {
    let mut rec = lib.all.get(inst_or_receipt).cloned().unwrap_or_default();
    if let Some(i) = rec.get("instance").and_then(|i| i.as_str()) {
        rec = lib.all.get(i).cloned().unwrap_or_default();
    }
    let sources = credentials::from_instance(&rec)?;
    let operator = parse_secrets(&w.secrets)?;
    for (name, _) in &sources {
        if operator.iter().any(|(n, _)| n == name) {
            anyhow::bail!("credential `{name}` comes from the instance; do not also pass --secret {name}=…");
        }
    }
    Ok(sources)
}

/// Run `f` against the live world: the evaluator under the grants, secrets and fetched
/// credentials, the wall clock, live progress, and the interrupt flag.
fn with_world<T>(
    lib: &command::Library,
    w: &WorldArgs,
    creds: Vec<(String, Box<dyn credentials::Source>)>,
    dry_run: bool,
    f: impl FnOnce(&mut command::Env) -> Result<T>,
) -> Result<T> {
    let operator = parse_secrets(&w.secrets)?;
    // The first fetch happens now, before any step: a missing login stops the run here.
    for (name, src) in &creds {
        src.token().map_err(|e| anyhow::anyhow!("credentials-unavailable: {name} from {}: {e:#} — nothing ran", src.describe()))?;
        eprintln!("credentials {name} from {}", src.describe());
    }
    install_interrupt_handler();
    nl_validator::set_resolver(lib.bodies.clone());
    let grants = w.grants.clone();
    let call = |body: &serde_json::Value, args: &[serde_json::Value], run_secrets: &[(String, String)]| -> Result<serde_json::Value> {
        let mut fetched = Vec::with_capacity(creds.len());
        for (name, src) in &creds {
            fetched.push((name.clone(), src.token().map_err(|e| anyhow::anyhow!("credentials-unavailable: {name} from {}: {e:#}", src.describe()))?));
        }
        nl_validator::set_effect_grants(grants.iter().cloned());
        nl_validator::set_effect_secrets(operator.iter().cloned().chain(fetched).chain(run_secrets.iter().cloned()));
        let r = nl_validator::eval_body(body, args);
        nl_validator::clear_effects();
        r
    };
    // Sleep in one-second slices so an interrupt ends a wait promptly.
    let sleep = |n: u64| {
        for _ in 0..n {
            if INTERRUPTED.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    };
    let progress = match &w.progress {
        Some(p) => Some(Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(p)?)),
        None => None,
    };
    let event = |e: &kitchen::Event| {
        let when = command::utc_now();
        eprintln!("{when} {:<8} {:<52} {}", e.phase.to_uppercase(), e.label, e.detail);
        if let Some(f) = &progress {
            use std::io::Write;
            let line = serde_json::json!({ "time": when, "index": e.index, "label": e.label, "phase": e.phase, "detail": e.detail });
            let mut f = f.lock().unwrap_or_else(|p| p.into_inner());
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    };
    let interrupted = || INTERRUPTED.load(Ordering::SeqCst);
    let bodies = lib.bodies.clone();
    let init_thread = move || nl_validator::set_resolver(bodies.clone());
    let world = kitchen::World {
        call: &call,
        sleep: &sleep,
        secret: &kitchen::os_secret,
        event: &event,
        interrupted: &interrupted,
        init_thread: &init_thread,
        parallel: w.parallel.max(1),
    };
    let mut now = command::utc_now;
    let mut env = command::Env { world, now: &mut now, dry_run };
    let r = f(&mut env);
    nl_validator::clear_resolver();
    if INTERRUPTED.load(Ordering::SeqCst) {
        eprintln!("INTERRUPTED  no new step started after the interrupt; the receipt records where the run stopped");
    }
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
    if o.receipt.is_null() {
        // A dry run: nothing ran and there is no receipt; the checked plan is kept for review.
        if o.plan.get("steps").is_some() {
            let name = format!("plan-{stem}-{}.json", short(&o.plan));
            publish(&w.records, &name, &o.plan)?;
            println!("plan       {} -> {}", o.plan["hash"].as_str().unwrap_or(""), w.records.join(name).display());
        }
        return Ok(());
    }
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
    let call = |body: &serde_json::Value, args: &[serde_json::Value], run_secrets: &[(String, String)]| -> Result<serde_json::Value> {
        nl_validator::set_effect_grants(grants.iter().cloned());
        nl_validator::set_effect_secrets(operator_secrets.iter().cloned().chain(run_secrets.iter().cloned()));
        let r = nl_validator::eval_body(body, args);
        nl_validator::clear_effects();
        r
    };
    let sleep = |n: u64| std::thread::sleep(std::time::Duration::from_secs(n));
    let world = kitchen::World::new(&call, &sleep, &kitchen::os_secret);
    let r = kitchen::run_plan(plan, records, bodies, false, &world);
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
        Commands::Plan { input, wait_absent, wait_ready_all, out } => {
            let v = nl_validator::read_json(&input)?;
            let planned = planner::plan(&planner::PlanInput::from_json(&v, wait_absent, wait_ready_all)?)?;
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
        Commands::Provision { needs, plate, instance, dry_run, world } => {
            let lib = command::Library::load(&world.records)?;
            let creds = credentials_for(&lib, &instance, &world)?;
            let o = with_world(&lib, &world, creds, dry_run, |env| command::provision(&lib, &needs, &plate, &instance, env))?;
            finish(o, &world, &stem(&lib, &instance, ""))
        }
        Commands::Scrub { receipt, confirm, keep, dry_run, world } => {
            let lib = command::Library::load(&world.records)?;
            if !dry_run {
                let lineage = lib.all.get(&receipt).and_then(|r| r.get("lineage")).and_then(|l| l.as_str()).unwrap_or("").to_string();
                if confirm.as_deref() != Some(lineage.as_str()) {
                    anyhow::bail!("scrub deletes: confirm with --confirm {lineage} (the receipt's lineage), or look first with --dry-run — nothing ran");
                }
            }
            let creds = credentials_for(&lib, &receipt, &world)?;
            let o = with_world(&lib, &world, creds, dry_run, |env| command::scrub(&lib, &receipt, &keep, env))?;
            finish(o, &world, &stem(&lib, &receipt, "-scrub"))
        }
        Commands::Audit { receipt, world } => {
            let lib = command::Library::load(&world.records)?;
            let creds = credentials_for(&lib, &receipt, &world)?;
            let (lines, leftovers) = with_world(&lib, &world, creds, false, |env| command::audit(&lib, &receipt, env))?;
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
