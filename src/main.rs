// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

mod bundled_profiles;
mod explain;

use bundled_profiles::PROFILES;
use clap::{Parser, Subcommand};
use lspcheck::checks::{self, Config};
use lspcheck::compare;
use lspcheck::process::{self, SENTINEL_ARG, ServerCommand};
use lspcheck::profile;
use lspcheck::replay;
use lspcheck::report;
use std::ffi::OsString;
use std::io::Write;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

const QUICK_START: &str = "Check a language server over stdio. Put its command and arguments after `--`.

Check startup and shutdown with basedpyright on your PATH
  lspcheck --only L1,L4 -- basedpyright-langserver --stdio

Save an example to a new file, review it, then run it
  lspcheck profile show basedpyright > basedpyright.toml
  lspcheck --profile basedpyright.toml --brief --progress

Find more examples or investigate a result
  lspcheck profile list
  lspcheck explain L4";

#[derive(Parser)]
#[command(
    version,
    about = QUICK_START,
    override_usage = "lspcheck [OPTIONS] -- <SERVER> [ARGS]...
       lspcheck --profile <PATH> [OPTIONS]
       lspcheck <COMMAND>",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,

    /// Server command and arguments after `--`. Defaults to the profile's server.command.
    #[arg(last = true, value_name = "SERVER")]
    server: Vec<OsString>,

    /// Run only these comma-separated check IDs. Use `lspcheck list` to see them.
    #[arg(long, value_delimiter = ',', value_name = "IDS", help_heading = "Run checks")]
    only: Vec<String>,

    /// Load a TOML profile for the server and workspace.
    ///
    /// Use `lspcheck profile list` to find built-in examples.
    /// Profiles can also set timeouts, client settings, allowances and the document for K1.
    /// A command-line flag overrides the profile, which overrides the default.
    #[arg(long, value_name = "PATH", help_heading = "Run checks")]
    profile: Option<PathBuf>,

    /// Exit 1 for a SHOULD or POLICY failure that would otherwise exit 0.
    ///
    /// A failed MUST takes precedence (exit 1), followed by an ERROR (exit 2).
    #[arg(long, help_heading = "Run checks")]
    strict: bool,

    /// Show only FAIL and ERROR check rows plus overall counts in the terminal.
    ///
    /// Report files and transcripts are unchanged.
    #[arg(long, help_heading = "Reports and transcripts")]
    brief: bool,

    /// Print each scenario's number and name to stderr as it starts.
    #[arg(long, help_heading = "Reports and transcripts")]
    progress: bool,

    /// Write a JSON report.
    #[arg(long, value_name = "PATH", help_heading = "Reports and transcripts")]
    json: Option<PathBuf>,

    /// Write a JUnit XML report.
    #[arg(long, value_name = "PATH", help_heading = "Reports and transcripts")]
    junit: Option<PathBuf>,

    /// Write a Markdown summary.
    #[arg(long, value_name = "PATH", help_heading = "Reports and transcripts")]
    markdown: Option<PathBuf>,

    /// Save a JSON Lines transcript for each scenario in this directory.
    #[arg(long, value_name = "DIR", help_heading = "Reports and transcripts")]
    transcripts: Option<PathBuf>,

    /// Seconds to wait for initialize and R3's large-document probe
    /// [default: 30, or the profile's startup_timeout].
    #[arg(long, value_name = "SECS", help_heading = "Timeouts")]
    startup_timeout: Option<u64>,

    /// Seconds to wait for other responses [default: 10, or the profile's request_timeout].
    #[arg(long, value_name = "SECS", help_heading = "Timeouts")]
    timeout: Option<u64>,

    /// Seconds to wait for the server to stop after exit [default: 5, or the profile's exit_timeout].
    #[arg(long, value_name = "SECS", help_heading = "Timeouts")]
    exit_timeout: Option<u64>,

    /// Maximum frame body to inspect in MiB.
    ///
    /// Larger frames are skipped. A check that needs the missing evidence reports ERROR.
    #[arg(long, default_value_t = 64, value_name = "MIB", help_heading = "Size limits")]
    max_frame_mib: usize,

    /// Maximum stdout to inspect per scenario in MiB.
    #[arg(long, default_value_t = 256, value_name = "MIB", help_heading = "Size limits")]
    max_output_mib: usize,

    /// MiB of text in the large document sent by R3 (must be greater than zero).
    #[arg(long, default_value = "4", value_name = "MIB", help_heading = "Size limits")]
    large_document_mib: NonZeroUsize,

    /// Run M1 to M3 with seeded edits to the profile's files.
    ///
    /// Uses `[mutation].files` or, if absent, `[document]`. Without either, M1 to M3 are SKIP.
    #[arg(long, help_heading = "Mutation (experimental)")]
    mutate: bool,

    /// Set the mutation seed instead of using the profile's or a random one. Requires --mutate.
    #[arg(long, value_name = "N", requires = "mutate", help_heading = "Mutation (experimental)")]
    mutation_seed: Option<u64>,

    /// Set the case count instead of using the profile's or 20. Requires --mutate.
    #[arg(long, value_name = "N", requires = "mutate", help_heading = "Mutation (experimental)")]
    mutation_cases: Option<u64>,

    /// Try to shorten one reproduced M1 or K1 mutation failure. Requires --mutate.
    ///
    /// Use --transcripts to save the confirmed case for replay. Extra sessions
    /// share the mutation deadline and never change verdicts.
    #[arg(long, requires = "mutate", help_heading = "Mutation (experimental)")]
    minimize: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// List every check with its basis and specification section.
    List,
    /// Explain a check and show how to investigate it, for example `lspcheck explain L4`.
    Explain {
        /// Check ID from `lspcheck list`.
        id: String,
    },
    /// Browse the built-in example profiles without starting a server.
    #[command(subcommand)]
    Profile(ProfileCmd),
    /// Save a portable baseline from a reviewed JSON report.
    ///
    /// Keeps verdicts, public failure codes, host and run settings. Omits
    /// the server command, profile path and diagnostics. Review the checks
    /// and accepted failures before sharing. No server is started.
    Baseline {
        /// Full report saved with --json by this lspcheck version.
        #[arg(value_name = "REFERENCE.json")]
        reference: PathBuf,
        /// Require another full report from the same setup to agree on
        /// verdicts, causes and K1 coverage. Repeat for additional runs.
        /// Any mismatch exits 2 without creating the baseline.
        #[arg(long, value_name = "REPORT.json")]
        confirm: Vec<PathBuf>,
        /// Create a new baseline file. Existing paths are never overwritten.
        #[arg(long, value_name = "PATH")]
        output: PathBuf,
    },
    /// Compare a baseline with a JSON report for new failures and lost coverage.
    ///
    /// Use reports from the same lspcheck version. No server is started.
    /// Invalid or incompatible inputs exit 2. For comparable reports, a new
    /// MUST failure exits 1 even if coverage is incomplete. Otherwise lost
    /// coverage or an inconclusive run exits 2. Known failures are allowed.
    /// When both failures record causes, a cause absent from the baseline
    /// counts as a new failure even if the check already failed there.
    Compare {
        /// Reviewed full report or portable baseline made by this version.
        #[arg(value_name = "BASELINE.json")]
        baseline: PathBuf,
        /// Report from the run to check.
        #[arg(value_name = "CURRENT.json")]
        current: PathBuf,
        /// Also fail on new SHOULD and POLICY failures.
        #[arg(long)]
        strict: bool,
        /// Require K1 to recheck every baseline method. Both runs must
        /// record at least one method. Unmet requirements make the
        /// comparison incomplete.
        #[arg(long)]
        require_k1_coverage: bool,
        /// Save every check's before and after verdicts as JSON in a new file.
        #[arg(long, value_name = "PATH")]
        json: Option<PathBuf>,
        /// Save the comparison as a Markdown summary in a new file.
        #[arg(long, value_name = "PATH")]
        markdown: Option<PathBuf>,
    },
    /// Re-run a recorded session against a server, without judging checks.
    Replay {
        /// The transcript to replay (a .jsonl file from --transcripts).
        transcript: PathBuf,
        /// The server command and its arguments, after `--`.
        #[arg(last = true, value_name = "SERVER")]
        server: Vec<OsString>,
        /// Seconds to wait for each response.
        #[arg(long, default_value_t = 10, value_name = "SECS")]
        timeout: u64,
        /// Seconds to wait for the server to exit.
        #[arg(long, default_value_t = 5, value_name = "SECS")]
        exit_timeout: u64,
        /// Write the replay's own transcript here.
        #[arg(long = "transcript", value_name = "PATH")]
        output: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ProfileCmd {
    /// List the names accepted by `lspcheck profile show`.
    List,
    /// Print a profile as TOML, for example `lspcheck profile show gopls > gopls.toml`.
    ///
    /// Redirect to a new file. Review the command and install the server before using --profile.
    Show {
        /// Name from `lspcheck profile list`, without the .toml extension.
        name: String,
    },
}

// A truncated profile can still be valid TOML. Report a failed redirect.
fn print_text(text: &str) {
    let mut out = std::io::stdout().lock();
    if let Err(e) = out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        let _ = writeln!(std::io::stderr().lock(), "lspcheck: can't write to stdout: {e}");
        std::process::exit(2);
    }
}

fn unknown_check(id: &str) -> ! {
    let _ = writeln!(std::io::stderr().lock(), "lspcheck: unknown check {id:?}. Use `lspcheck list` to see check IDs.");
    std::process::exit(2);
}

// Publish only complete files. Never overwrite either input, even through
// a hard link, or silently replace one output with the other.
fn write_new(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(text.as_bytes())?;
    file.persist_noclobber(path)?;
    Ok(())
}

fn run_baseline(reference: &Path, confirm: &[PathBuf], output: &Path) -> Result<(), String> {
    let baseline = compare::Baseline::from_files(reference, confirm)?;
    let text = serde_json::to_string_pretty(&baseline).expect("baseline serializes");
    write_new(output, &(text + "\n")).map_err(|e| format!("can't create --output file: {}", e.kind()))?;
    writeln!(std::io::stdout().lock(), "{}", baseline.summary()).map_err(|e| format!("can't write the summary: {e}"))
}

fn run_comparison(
    baseline: &Path,
    current: &Path,
    options: compare::Options,
    json: Option<&Path>,
    markdown: Option<&Path>,
) -> Result<i32, String> {
    let comparison = compare::files_with_options(baseline, current, options)?;
    if json.is_some() && json == markdown {
        return Err("use different paths for --json and --markdown".into());
    }
    for warning in comparison.warnings() {
        let _ = writeln!(std::io::stderr().lock(), "warning: {warning}");
    }
    std::io::stdout()
        .lock()
        .write_all(comparison.terminal().as_bytes())
        .map_err(|e| format!("can't write the comparison: {e}"))?;
    // tempfile errors can include the output directory and a random name.
    if let Some(path) = markdown {
        write_new(path, &comparison.markdown()).map_err(|e| format!("can't create --markdown file: {}", e.kind()))?;
    }
    if let Some(path) = json {
        let text = serde_json::to_string_pretty(&comparison).expect("comparison serializes");
        write_new(path, &(text + "\n")).map_err(|e| format!("can't create --json file: {}", e.kind()))?;
    }
    Ok(comparison.status)
}

fn main() {
    match std::env::args_os().nth(1) {
        Some(arg) if arg == SENTINEL_ARG => return process::run_sentinel(),
        None => {
            eprintln!("{QUICK_START}\n\nUse `lspcheck list` for check IDs or `lspcheck --help` for all options.");
            std::process::exit(2);
        }
        Some(_) => {}
    }
    let cli = Cli::parse();
    if let Some(Cmd::Explain { id }) = cli.command {
        let text = explain::explain(&id).unwrap_or_else(|| unknown_check(&id));
        return print_text(&text);
    }
    if let Some(Cmd::Profile(command)) = cli.command {
        match command {
            ProfileCmd::List => {
                let names: String = PROFILES.iter().map(|(name, _)| format!("{name}\n")).collect();
                print_text(&names);
            }
            ProfileCmd::Show { name } => {
                let Some((_, text)) = PROFILES.iter().find(|(stem, _)| *stem == name) else {
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "lspcheck: unknown profile {name:?}. Use `lspcheck profile list` to see example names."
                    );
                    std::process::exit(2);
                };
                print_text(text);
            }
        }
        return;
    }
    if let Some(Cmd::List) = cli.command {
        for c in checks::CATALOGUE {
            println!("{:<3} {:<6} {}\n    {}", c.id, c.basis.label(), c.title, checks::spec_url(c));
        }
        return;
    }
    if let Some(Cmd::Baseline { reference, confirm, output }) = cli.command {
        if let Err(e) = run_baseline(&reference, &confirm, &output) {
            let _ = writeln!(std::io::stderr().lock(), "lspcheck baseline: {e}");
            std::process::exit(2);
        }
        return;
    }
    if let Some(Cmd::Compare { baseline, current, strict, require_k1_coverage, json, markdown }) = cli.command {
        let options = compare::Options { strict, require_k1_coverage };
        match run_comparison(&baseline, &current, options, json.as_deref(), markdown.as_deref()) {
            Ok(status) => std::process::exit(status),
            Err(e) => {
                let _ = writeln!(std::io::stderr().lock(), "lspcheck compare: {e}");
                std::process::exit(2);
            }
        }
    }
    if let Some(Cmd::Replay { transcript, server, timeout, exit_timeout, output }) = cli.command {
        if server.is_empty() {
            eprintln!(
                "lspcheck replay: give the server command after `--`, for example: lspcheck replay t.jsonl -- gopls"
            );
            std::process::exit(2);
        }
        let output = output.unwrap_or_else(|| {
            let mut p = transcript.clone();
            let stem =
                transcript.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "transcript".into());
            p.set_file_name(format!("{stem}.replay.jsonl"));
            p
        });
        match std::fs::symlink_metadata(&output) {
            Ok(_) => {
                eprintln!(
                    "lspcheck replay: output {} already exists; pass --transcript to choose another path or remove it",
                    output.display()
                );
                std::process::exit(2);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                eprintln!("lspcheck replay: can't inspect output {}: {e}", output.display());
                std::process::exit(2);
            }
        }
        process::enable_subreaper();
        process::stop_children_with_lspcheck();
        let server_cmd = ServerCommand::new(&server);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
        match rt.block_on(replay::replay(
            &transcript,
            &server_cmd,
            Duration::from_secs(timeout),
            Duration::from_secs(exit_timeout),
            &output,
        )) {
            Ok(summary) => {
                print!("{}", summary.render());
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("lspcheck replay: {e}");
                std::process::exit(2);
            }
        }
    }
    // A bad profile fails here, before any server starts.
    let loaded = match &cli.profile {
        Some(path) => match profile::load(path) {
            Ok(p) => Some(p),
            Err(e) => {
                eprintln!("lspcheck: {e}");
                std::process::exit(2);
            }
        },
        None => None,
    };
    let Some(argv) = profile::server_argv(&cli.server, loaded.as_ref()) else {
        match &cli.profile {
            Some(path) => {
                eprintln!("lspcheck: give the server command after `--` or as server.command in {}", path.display())
            }
            None => eprintln!("lspcheck: give the server command after `--`, for example: lspcheck -- gopls"),
        }
        std::process::exit(2);
    };
    for id in &cli.only {
        if !checks::CATALOGUE.iter().any(|c| c.id == id) {
            unknown_check(id);
        }
    }
    let p = loaded.unwrap_or_default();
    for warning in &p.warnings {
        // Advisory: a stderr that can't be written stops nothing.
        let _ = writeln!(std::io::stderr().lock(), "lspcheck: warning: {warning}");
    }
    let request_timeout = profile::timeout(cli.timeout, p.request_timeout, 10);
    let mutation = if cli.mutate {
        match profile::mutation_settings(&p, cli.mutation_seed, cli.mutation_cases, request_timeout) {
            Ok(mut settings) => {
                settings.seed.get_or_insert_with(profile::random_seed);
                Some(settings)
            }
            Err(e) => {
                eprintln!("lspcheck: {e}");
                std::process::exit(2);
            }
        }
    } else {
        None
    };
    if let Some(dir) = &cli.transcripts
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        eprintln!("lspcheck: can't create {}: {e}", dir.display());
        std::process::exit(2);
    }
    process::enable_subreaper();
    process::stop_children_with_lspcheck();
    let cfg = Config {
        server: ServerCommand::new(&argv),
        sentinel: std::env::current_exe().ok(),
        request_timeout,
        startup_timeout: profile::timeout(cli.startup_timeout, p.startup_timeout, 30),
        exit_timeout: profile::timeout(cli.exit_timeout, p.exit_timeout, 5),
        leftover_grace: Duration::from_secs(1),
        startup_settle: Duration::from_millis(300),
        large_document_mib: cli.large_document_mib.get(),
        max_body: cli.max_frame_mib.saturating_mul(1024 * 1024),
        max_output: cli.max_output_mib.saturating_mul(1024 * 1024),
        transcripts: cli.transcripts.clone(),
        workspace: p.workspace,
        initialization_options: p.initialization_options,
        client_capabilities: p.client_capabilities,
        remove_capabilities: p.remove_capabilities,
        configuration: p.configuration,
        allowed_descendants: p.allowed_descendants,
        skip: p.skip,
        document: p.document,
        mutation,
        minimize: cli.minimize,
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    let progress = |current, total, name: &str| {
        if cli.progress {
            let _ = writeln!(std::io::stderr().lock(), "lspcheck: [{current}/{total}] running {name}");
        }
    };
    let runs = match rt.block_on(checks::run_with_progress(&cfg, &cli.only, progress)) {
        Ok(runs) => runs,
        Err(e) => {
            eprintln!("lspcheck: {e}");
            std::process::exit(2);
        }
    };
    let server = cfg.server.display();
    let profile_path = cli.profile.as_deref();
    let _ = report::print_terminal(&mut std::io::stdout().lock(), &server, profile_path, &runs, cli.brief);
    let argv: Vec<String> = argv.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    if let Some(path) = &cli.json {
        let report = report::json_report(&argv, profile_path, &runs, &cfg);
        let text = serde_json::to_string_pretty(&report).expect("report serializes");
        if let Err(e) = std::fs::write(path, text + "\n") {
            eprintln!("lspcheck: can't write {}: {e}", path.display());
            std::process::exit(2);
        }
    }
    if let Some(path) = &cli.junit
        && let Err(e) = std::fs::write(path, report::junit_report(&argv, &runs))
    {
        eprintln!("lspcheck: can't write {}: {e}", path.display());
        std::process::exit(2);
    }
    if let Some(path) = &cli.markdown
        && let Err(e) = std::fs::write(path, report::markdown_report(&argv, &runs))
    {
        eprintln!("lspcheck: can't write {}: {e}", path.display());
        std::process::exit(2);
    }
    std::process::exit(report::exit_code(&runs, cli.strict));
}
