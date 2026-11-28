//! Command line. Every command can print `qpass.cli.v1`. The gate exits 0, 1, or 2.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::complain::{self, Refusal};
use crate::engine::{self, RunOpts};
use crate::init;
use crate::model::SCHEMA_CLI;
use crate::util::Error;

#[derive(Parser)]
#[command(
    name = "qpass",
    version,
    about = "QPASS audit: quality, performance, anti-fragility, speed, and size"
)]
struct Cli {
    /// Print a versioned JSON object on stdout.
    #[arg(long, global = true)]
    json: bool,
    /// Print a human-readable summary instead of JSON.
    #[arg(long, global = true, conflicts_with = "json")]
    human: bool,
    /// Repository root. Defaults to the current directory, walking up to a qpass.toml.
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    /// Pass `--offline` to cargo commands.
    #[arg(long, global = true)]
    offline: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Detect the repo and write a starting qpass.toml.
    Init,
    /// Run one pass. Resumes an unfinished run.
    Run(RunArgs),
    /// Print scope hashes.
    Scope,
    /// Measure metrics without writing the run log.
    Measure(MeasureArgs),
    /// Compare two runs. Exit 0 pass, 1 fail, 2 cannot judge.
    Gate(GateArgs),
    /// Append or compact the logs.
    Log(LogArgs),
    /// Show the current run, lock, and budget flag.
    Status,
    /// Validate this run's JSON against the schemas.
    #[command(name = "check-outputs")]
    CheckOutputs,
    /// Decide routine or escalate from the diff and qpass.toml.
    Route(RouteArgs),
    /// Re-run a finding's reproduction command.
    Disprove(DisproveArgs),
    /// Replay a noise-percent edit through the gate.
    Replay(ReplayArgs),
    /// Record one sentence in complaints.md and the findings log. Exit 2 when it is empty.
    Complain(ComplainArgs),
}

#[derive(Parser)]
struct RunArgs {
    /// `daily` or `full`.
    #[arg(long, default_value = "daily")]
    pass: String,
    /// Continue a finished run as a no-op, or an unfinished one.
    #[arg(long)]
    resume: bool,
    /// Start a new run even if one is unfinished.
    #[arg(long)]
    fresh: bool,
    /// Wall-clock budget in seconds. Overrides the pass budget.
    #[arg(long)]
    budget_sec: Option<u64>,
    /// Child-process parallelism. Overrides the core-and-memory formula.
    #[arg(long)]
    jobs: Option<usize>,
    /// Token count supplied by the caller, recorded on the audit cost row.
    #[arg(long)]
    tokens: Option<u64>,
}

#[derive(Parser)]
struct MeasureArgs {
    #[arg(long)]
    axis: Option<String>,
    #[arg(long)]
    tier: Option<u8>,
    #[arg(long)]
    jobs: Option<usize>,
}

#[derive(Parser)]
struct GateArgs {
    #[arg(long)]
    base: String,
    #[arg(long)]
    head: String,
    /// `audit` (default): every metric gates and one axis must improve.
    /// `build`: a feature build; `report_only_in_build` metrics are shown, not judged,
    /// and nothing has to improve, but quality and every other metric still gate.
    #[arg(long, default_value = "audit", value_parser = ["audit", "build"])]
    mode: String,
}

#[derive(Parser)]
struct LogArgs {
    #[command(subcommand)]
    action: LogAction,
}

#[derive(Subcommand)]
enum LogAction {
    /// Append one JSON object from stdin.
    Append {
        /// `finding` or `metrics`.
        #[arg(long)]
        kind: String,
    },
    /// Keep the latest row per finding and archive old fixed rows.
    Compact,
}

#[derive(Parser)]
struct RouteArgs {
    /// JSON object of extra facts to OR into the detected ones.
    #[arg(long)]
    facts: Option<PathBuf>,
}

#[derive(Parser)]
struct DisproveArgs {
    #[arg(long)]
    id: String,
}

#[derive(Parser)]
struct ReplayArgs {
    /// TOML file with schema qpass.thresholds.v1 and noise_percent.
    #[arg(long)]
    candidate: PathBuf,
}

#[derive(Parser)]
struct ComplainArgs {
    /// What annoyed you, in one sentence.
    sentence: String,
    /// Session id. Defaults to QPASS_SESSION, then `-`.
    #[arg(long)]
    session: Option<String>,
    /// Project tag. Defaults to the repository folder name.
    #[arg(long)]
    project: Option<String>,
}

pub fn main_from(args: Vec<String>) -> ExitCode {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return ExitCode::from(1);
        }
    };
    let root = cli
        .root
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    // Resolved once: commands run with the root as their folder, so a relative path built
    // from it later (cargo's manifest path) would point inside the root a second time.
    let root = std::path::absolute(&root).unwrap_or(root);
    let command_name = command_name(&cli.command);
    let result = dispatch(&cli, &root);
    match result {
        Ok(Outcome::Value(value)) => emit(cli.json, cli.human, command_name, true, &value, None),
        Ok(Outcome::Unfinished(value)) => {
            emit(cli.json, cli.human, command_name, false, &value, Some(1))
        }
        Ok(Outcome::Gate(report)) => emit(
            cli.json,
            cli.human,
            command_name,
            true,
            &report,
            Some(report.exit),
        ),
        Ok(Outcome::Refused(reason)) => {
            fail(cli.json, command_name, &Error::Msg(reason));
            ExitCode::from(2)
        }
        Err(err) => {
            fail(cli.json, command_name, &err);
            // A gate that could not load its runs cannot judge; 1 would read as a regression.
            ExitCode::from(if command_name == "gate" { 2 } else { 1 })
        }
    }
}

enum Outcome {
    Value(serde_json::Value),
    /// A run that stopped before it closed (out of budget): its data, and exit 1.
    Unfinished(serde_json::Value),
    Gate(engine::GateReport),
    /// Input refused before anything was written: its reason, and exit 2.
    Refused(String),
}

fn dispatch(cli: &Cli, root: &std::path::Path) -> Result<Outcome, Error> {
    match &cli.command {
        Command::Init => {
            let report = init::init_at(root)?;
            Ok(Outcome::Value(
                serde_json::to_value(report).map_err(|err| Error::Msg(err.to_string()))?,
            ))
        }
        Command::Run(args) => {
            let report = engine::run(&RunOpts {
                root: root.to_path_buf(),
                pass: args.pass.clone(),
                resume: args.resume,
                fresh: args.fresh,
                jobs: args.jobs,
                budget_sec: args.budget_sec,
                tokens: args.tokens,
                offline: cli.offline,
            })?;
            let finished = report.finished;
            let value = serde_json::to_value(report).map_err(|err| Error::Msg(err.to_string()))?;
            Ok(if finished {
                Outcome::Value(value)
            } else {
                Outcome::Unfinished(value)
            })
        }
        Command::Scope => {
            let report = engine::scope_at(root)?;
            Ok(Outcome::Value(
                serde_json::to_value(report).map_err(|err| Error::Msg(err.to_string()))?,
            ))
        }
        Command::Measure(args) => {
            let report = engine::measure_at(
                root,
                args.axis.as_deref(),
                args.tier,
                cli.offline,
                args.jobs,
            )?;
            Ok(Outcome::Value(
                serde_json::to_value(report).map_err(|err| Error::Msg(err.to_string()))?,
            ))
        }
        Command::Gate(args) => Ok(Outcome::Gate(engine::gate_at(
            root, &args.base, &args.head, &args.mode,
        )?)),
        Command::Log(args) => match &args.action {
            LogAction::Append { kind } => {
                let mut line = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut line)
                    .map_err(|err| Error::Msg(err.to_string()))?;
                engine::log_append(root, kind, &line)?;
                Ok(Outcome::Value(serde_json::json!({ "appended": kind })))
            }
            LogAction::Compact => {
                let report = engine::log_compact(root)?;
                Ok(Outcome::Value(
                    serde_json::to_value(report).map_err(|err| Error::Msg(err.to_string()))?,
                ))
            }
        },
        Command::Status => {
            let report = engine::status_at(root)?;
            Ok(Outcome::Value(
                serde_json::to_value(report).map_err(|err| Error::Msg(err.to_string()))?,
            ))
        }
        Command::CheckOutputs => {
            let report = engine::check_outputs(root)?;
            if report.ok {
                Ok(Outcome::Value(
                    serde_json::to_value(report).map_err(|err| Error::Msg(err.to_string()))?,
                ))
            } else {
                Err(Error::Msg(report.errors.join("; ")))
            }
        }
        Command::Route(args) => {
            let report = engine::route_at(root, args.facts.as_deref())?;
            Ok(Outcome::Value(
                serde_json::to_value(report).map_err(|err| Error::Msg(err.to_string()))?,
            ))
        }
        Command::Disprove(args) => {
            let report = engine::disprove_at(root, &args.id)?;
            Ok(Outcome::Value(
                serde_json::to_value(report).map_err(|err| Error::Msg(err.to_string()))?,
            ))
        }
        Command::Replay(args) => Ok(Outcome::Gate(engine::replay_at(root, &args.candidate)?)),
        Command::Complain(args) => match complain::complain(
            root,
            &args.sentence,
            args.session.as_deref(),
            args.project.as_deref(),
        ) {
            Ok(entry) => Ok(Outcome::Value(
                serde_json::to_value(entry).map_err(|err| Error::Msg(err.to_string()))?,
            )),
            Err(Refusal::EmptySentence) => Ok(Outcome::Refused(
                "complain: the sentence is empty; say what annoyed you".to_string(),
            )),
            Err(Refusal::Failed(err)) => Err(err),
        },
    }
}

fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Init => "init",
        Command::Run(_) => "run",
        Command::Scope => "scope",
        Command::Measure(_) => "measure",
        Command::Gate(_) => "gate",
        Command::Log(_) => "log",
        Command::Status => "status",
        Command::CheckOutputs => "check-outputs",
        Command::Route(_) => "route",
        Command::Disprove(_) => "disprove",
        Command::Replay(_) => "replay",
        Command::Complain(_) => "complain",
    }
}

fn emit(
    json: bool,
    human: bool,
    command: &str,
    ok: bool,
    data: &impl Serialize,
    gate: Option<u8>,
) -> ExitCode {
    if json {
        match serde_json::to_value(data) {
            Ok(value) => {
                let envelope = serde_json::json!({
                    "schema": SCHEMA_CLI,
                    "command": command,
                    "ok": ok,
                    "data": value,
                });
                println!("{envelope}");
            }
            Err(err) => {
                eprintln!("{err}");
                return ExitCode::from(1);
            }
        }
    } else if human {
        match serde_json::to_value(data) {
            Ok(value) => print!("{}", format_human(command, &value)),
            Err(err) => {
                eprintln!("{err}");
                return ExitCode::from(1);
            }
        }
    } else if let Ok(text) = serde_json::to_string_pretty(data) {
        println!("{text}");
    }
    ExitCode::from(gate.unwrap_or(0))
}

fn format_human(command: &str, value: &serde_json::Value) -> String {
    let mut out = String::new();
    match command {
        "init" => {
            let status = if value["created"].as_bool().unwrap_or(false) {
                "created"
            } else {
                "kept existing"
            };
            out.push_str(&format!(
                "qpass init: {status} {} (ecosystem: {}, gitignore_updated: {})\n",
                value["path"].as_str().unwrap_or("qpass.toml"),
                value["ecosystem"].as_str().unwrap_or("generic"),
                value["gitignore_updated"].as_bool().unwrap_or(false),
            ));
        }
        "run" => {
            out.push_str(&format!(
                "run {} | finished={} noop={} quality={} budget_exceeded={}\n",
                value["run_id"].as_str().unwrap_or("-"),
                value["finished"].as_bool().unwrap_or(false),
                value["noop"].as_bool().unwrap_or(false),
                value["quality"].as_str().unwrap_or("-"),
                value["budget_exceeded"].as_bool().unwrap_or(false),
            ));
            if let Some(notes) = value["notes"].as_array() {
                for note in notes {
                    if let Some(text) = note.as_str() {
                        out.push_str(&format!("note: {text}\n"));
                    }
                }
            }
        }
        "measure" => {
            out.push_str(&format!(
                "quality: {}\n",
                value["quality"].as_str().unwrap_or("-")
            ));
            if let Some(rows) = value["values"].as_array() {
                for row in rows {
                    let val = row["v"]
                        .as_f64()
                        .map(|n| format!("{n:.3}"))
                        .unwrap_or_else(|| "-".into());
                    let why = row["why"].as_str().unwrap_or("");
                    out.push_str(&format!(
                        "  {:<22} {:<15} {:>10}  {:<10} {}\n",
                        row["id"].as_str().unwrap_or("-"),
                        row["axis"].as_str().unwrap_or("-"),
                        val,
                        row["src"].as_str().unwrap_or("-"),
                        why,
                    ));
                }
            }
        }
        "gate" | "replay" => {
            out.push_str(&format!(
                "verdict: {} (mode: {}, base: {}, head: {})\n",
                value["verdict"].as_str().unwrap_or("-"),
                value["mode"].as_str().unwrap_or("-"),
                value["base"].as_str().unwrap_or("-"),
                value["head"].as_str().unwrap_or("-"),
            ));
            if let Some(improved) = value["improved"].as_array().filter(|a| !a.is_empty()) {
                let axes: Vec<&str> = improved.iter().filter_map(|v| v.as_str()).collect();
                out.push_str(&format!("improved: {}\n", axes.join(", ")));
            }
            if let Some(reasons) = value["reasons"].as_array().filter(|a| !a.is_empty()) {
                for r in reasons {
                    if let Some(text) = r.as_str() {
                        out.push_str(&format!("reason: {text}\n"));
                    }
                }
            }
            if let Some(rows) = value["rows"].as_array().filter(|a| !a.is_empty()) {
                for row in rows {
                    let base = row["base"]
                        .as_f64()
                        .map(|n| format!("{n:.3}"))
                        .unwrap_or_else(|| "-".into());
                    let head = row["head"]
                        .as_f64()
                        .map(|n| format!("{n:.3}"))
                        .unwrap_or_else(|| "-".into());
                    let gates = if row["gates"].as_bool().unwrap_or(true) {
                        "gate"
                    } else {
                        "report"
                    };
                    out.push_str(&format!(
                        "  {:<22} {:<15} {} -> {} (band {:.3}) [{} | {}]\n",
                        row["id"].as_str().unwrap_or("-"),
                        row["axis"].as_str().unwrap_or("-"),
                        base,
                        head,
                        row["band"].as_f64().unwrap_or(0.0),
                        row["movement"].as_str().unwrap_or("-"),
                        gates,
                    ));
                }
            }
        }
        "status" => {
            out.push_str(&format!(
                "run {} | step={} finished={} noop={} budget_exceeded={}\n",
                value["run_id"].as_str().unwrap_or("-"),
                value["step"].as_str().unwrap_or("-"),
                value["finished"].as_bool().unwrap_or(false),
                value["noop"].as_bool().unwrap_or(false),
                value["budget_exceeded"].as_bool().unwrap_or(false),
            ));
        }
        _ => {
            if let Ok(text) = serde_json::to_string_pretty(value) {
                out.push_str(&text);
                out.push('\n');
            }
        }
    }
    out
}

fn fail(json: bool, command: &str, err: &Error) {
    if json {
        let envelope = serde_json::json!({
            "schema": SCHEMA_CLI,
            "command": command,
            "ok": false,
            "error": err.to_string(),
        });
        println!("{envelope}");
    } else {
        eprintln!("{err}");
    }
}
