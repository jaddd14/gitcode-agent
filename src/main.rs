//! Command-line entry point; terminal integration is layered over the same agent.

use clap::{Parser, Subcommand};
use gitcode::{
    agent::{Agent, BASE_PROMPT},
    config::{self, Overrides},
    credentials::{self, Secret, Source},
    headless::{
        generate_completions, parse_stream_json_input, run_doctor_with_source, HeadlessEvent,
        OutputFormat,
    },
    logging::Logger,
    mcp::{add_mcp_server, list_mcp_servers, remove_mcp_server, McpServerConfig},
    perm::{Engine, Mode},
    provider::canonical::{Message, Role},
    theme::ColorMode,
    tools::Tools,
    usage::{render_cost_short, render_usage_panel, UsageLedger, UsageSummary},
    web_git::GitRepo,
};
use std::{collections::BTreeMap, io::IsTerminal, path::PathBuf};

mod detach;

#[derive(Parser)]
#[command(name = "gitcode", version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("GITCODE_COMMIT"), ")"), about = "Local-first terminal coding agent")]
struct Cli {
    /// Internal marker passed directly to the Windows multiplexer worker.
    #[arg(long, hide = true)]
    gitcode_psmux_worker: bool,
    #[command(subcommand)]
    command: Option<Commands>,
    #[arg(short = 'p', long = "print")]
    prompt: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    base_url: Option<String>,
    #[arg(long, value_parser = ["anthropic", "openai-chat", "openai-responses"])]
    protocol: Option<String>,
    #[arg(long, default_value = "text", value_parser = ["text", "json", "stream-json"])]
    output_format: String,
    #[arg(long, default_value = "text", value_parser = ["text", "stream-json"])]
    input_format: String,
    #[arg(long)]
    max_turns: Option<u32>,
    #[arg(long)]
    max_budget_usd: Option<f64>,
    #[arg(long)]
    dangerously_skip_permissions: bool,
    #[arg(long)]
    system_prompt: Option<String>,
    #[arg(long)]
    append_system_prompt: Option<String>,
    #[arg(long = "continue")]
    continue_session: bool,
    #[arg(long)]
    resume: Option<String>,
    #[arg(long = "add-dir")]
    add_dirs: Vec<PathBuf>,
    #[arg(long)]
    no_intro: bool,
    #[arg(long)]
    verbose: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Install a checksum-verified release update.
    Update,
    /// Execute a single non-interactive prompt (Codex CLI style).
    Exec {
        /// Prompt string to execute.
        prompt: String,
    },
    /// Run diagnostic checks on git, workspace, configuration, and credentials.
    Doctor {
        /// Emit structured JSON report.
        #[arg(long)]
        json: bool,
    },
    /// Generate shell completion script (`bash`, `zsh`, or `fish`).
    Completions {
        /// Target shell name.
        shell: String,
    },
    /// Inspect persisted token and cost ledger.
    Usage {
        /// Emit JSON summary.
        #[arg(long)]
        json: bool,
        /// Optional minimum timestamp in Unix milliseconds.
        #[arg(long)]
        since: Option<u64>,
        /// Limit the report to one recorded session ID.
        #[arg(long)]
        session: Option<String>,
        /// Select a UTC calendar period; JSON defaults to all time.
        #[arg(long, value_enum)]
        period: Option<UsagePeriod>,
    },
    /// Manage `.mcp.json` server entries (`list`, `add`, `remove`).
    Mcp {
        /// Action (`list`, `add`, or `remove`).
        action: String,
        /// Server name for `add` or `remove`.
        name: Option<String>,
        /// Command or URL for `add`.
        target: Option<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum UsagePeriod {
    Today,
    #[value(name = "7d")]
    LastWeek,
    #[value(name = "30d")]
    LastMonth,
    All,
}

impl UsagePeriod {
    fn summary(self, entries: &[gitcode::usage::UsageEntry], now_ms: u64) -> UsageSummary {
        let days = match self {
            Self::Today => 1,
            Self::LastWeek => 7,
            Self::LastMonth => 30,
            Self::All => return UsageSummary::from_entries(entries),
        };
        UsageSummary::for_utc_days(entries, now_ms, days)
    }
}

async fn run_usage(
    home: PathBuf,
    root: PathBuf,
    json: bool,
    since: Option<u64>,
    session: Option<String>,
    period: Option<UsagePeriod>,
) -> Result<(), String> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64;
    let entries = tokio::task::spawn_blocking(move || UsageLedger::open(&home)?.entries(since))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|entry| {
            entry.timestamp_ms <= now_ms
                && session
                    .as_deref()
                    .is_none_or(|session| entry.session_id == session)
        })
        .collect::<Vec<_>>();
    if json {
        let summary = period.unwrap_or(UsagePeriod::All).summary(&entries, now_ms);
        println!(
            "{}",
            serde_json::to_string(&summary).map_err(|e| e.to_string())?
        );
    } else if let Some(period) = period {
        println!("{}", render_cost_short(&period.summary(&entries, now_ms)));
    } else {
        let latest = entries
            .iter()
            .filter(|entry| std::path::Path::new(&entry.project) == root)
            .max_by_key(|entry| entry.timestamp_ms)
            .map(|entry| entry.session_id.as_str());
        let shown_session = if let Some(id) = session.as_deref() {
            println!("Session filter: {id}");
            Some(id)
        } else if let Some(id) = latest {
            println!("Latest matching session in this workspace: {id}");
            Some(id)
        } else {
            println!("No matching session recorded in this workspace.");
            None
        };
        for line in render_usage_panel(
            &entries,
            shown_session.unwrap_or_default(),
            now_ms,
            ColorMode::None,
        ) {
            if shown_session.is_some() || !line.starts_with("Current session:") {
                println!("{line}");
            }
        }
    }
    Ok(())
}

fn main() {
    if let Err(error) = detach::restore_environment() {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
    async_main();
}

#[tokio::main]
async fn async_main() {
    if let Err(error) = logged_run().await {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
}

async fn logged_run() -> Result<(), String> {
    // Parse first so help/version never create application state.
    let cli = Cli::parse();
    if cli.gitcode_psmux_worker {
        detach::prepare_psmux_worker()?;
    }
    gitcode::update::cleanup_old();
    if matches!(&cli.command, Some(Commands::Update)) {
        return gitcode::update::run().await;
    }
    if cli.command.is_none()
        && cli.prompt.is_none()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && !cli.gitcode_psmux_worker
        && detach::launch(cli.continue_session)?
    {
        return Ok(());
    }
    let home = gitcode::platform::home_dir()
        .ok_or("Could not locate the home directory (HOME or USERPROFILE)")?;
    let mut logger = tokio::task::spawn_blocking(move || {
        let directory = home.join(".gitcode");
        std::fs::create_dir_all(&directory).map_err(|_| "Could not create the log directory")?;
        let metadata = std::fs::symlink_metadata(&directory)
            .map_err(|_| "Could not inspect the log directory")?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err("The log path must be a regular directory".to_owned());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| "Could not secure the log directory")?;
        }
        let secrets = std::env::vars()
            .filter(|(key, _)| {
                let key = key.to_ascii_uppercase();
                key.contains("KEY")
                    || key.contains("TOKEN")
                    || key.contains("SECRET")
                    || key.contains("PASSWORD")
            })
            .map(|(_, value)| Secret::new(value))
            .collect();
        let mut logger = Logger::open(&directory.join("gitcode.log"), secrets)
            .map_err(|_| "Could not open the log")?;
        logger
            .record("info", "application started")
            .map_err(|_| "Could not write to the log")?;
        Ok::<_, String>(logger)
    })
    .await
    .map_err(|_| "Could not start logging")??;
    let result = run(cli, &mut logger).await;
    tokio::task::spawn_blocking(move || {
        let result = result.map_err(|message| logger.redact(&message));
        let (level, message) = match &result {
            Ok(()) => ("info", "application finished"),
            Err(message) => ("error", message.as_str()),
        };
        logger
            .record(level, message)
            .map_err(|_| "Could not write to the log")?;
        result
    })
    .await
    .map_err(|_| "Could not finish logging")?
}

async fn run_headless_turn(
    agent: &mut Agent,
    history: Vec<Message>,
    progress: Option<&tokio::sync::mpsc::Sender<gitcode::provider::canonical::Event>>,
    checkpoint: &gitcode::agent::TurnCheckpoint,
) -> (Result<gitcode::agent::Outcome, String>, bool) {
    let run = agent.run_with_checkpoint(history, progress, Some(checkpoint));
    tokio::pin!(run);
    tokio::select! {
        biased;
        outcome = &mut run => (outcome, false),
        signal = tokio::signal::ctrl_c() => match signal {
            Ok(()) => (Err("turn interrupted by operator".into()), true),
            Err(_) => (run.await, false),
        },
    }
}

async fn run(cli: Cli, logger: &mut Logger) -> Result<(), String> {
    let root = std::env::current_dir().map_err(|_| "Could not determine the working directory")?;
    let home = gitcode::platform::home_dir()
        .ok_or("Could not locate the home directory (HOME or USERPROFILE)")?;
    if let Some(Commands::Usage {
        json,
        since,
        session,
        period,
    }) = &cli.command
    {
        // The local ledger doesn't need provider configuration or credentials.
        return run_usage(home, root, *json, *since, session.clone(), *period).await;
    }
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let mut overrides = Overrides::new();
    if let Some(model) = cli.model.clone() {
        overrides.insert("model".into(), toml::Value::String(model));
    }
    if let Some(limit) = cli.max_turns {
        overrides.insert("max_turns".into(), toml::Value::Integer(i64::from(limit)));
    }
    let config_home = home.clone();
    let config_root = root.clone();
    let config_env = env.clone();
    let mut config_res = tokio::task::spawn_blocking(move || {
        config::load(&config_home, &config_root, &config_env, &overrides)
    })
    .await
    .map_err(|_| "Could not load configuration")?;
    if let Ok(config) = &mut config_res {
        if let Some(name) = cli.provider.as_deref() {
            if let Some(profile) = config.providers.iter().find(|profile| profile.name == name) {
                config.provider = profile.clone();
            } else {
                let preset = gitcode::provider::registry::presets()
                    .into_iter()
                    .find(|preset| preset.name == name)
                    .ok_or_else(|| format!("Unknown provider: {name}"))?;
                config.provider = config::Provider {
                    name: preset.name.into(),
                    base_url: preset.base_url.into(),
                    protocol: preset.protocol,
                    api_key_env: preset.key_env.into(),
                    ..config::Provider::default()
                };
            }
        }
        if let Some(url) = cli.base_url.as_ref() {
            config.provider.base_url.clone_from(url);
        }
        if let Some(protocol) = cli.protocol.as_deref() {
            config.provider.protocol = match protocol {
                "openai-chat" => config::Protocol::OpenaiChat,
                "openai-responses" => config::Protocol::OpenaiResponses,
                _ => config::Protocol::Anthropic,
            };
        }
        gitcode::theme::set_active(config.theme);
    }
    let access = if let Ok(cfg) = &config_res {
        let home = home.clone();
        let key_env = cfg.provider.api_key_env.clone();
        let env = env.clone();
        tokio::task::spawn_blocking(move || credentials::resolve_with_source(&home, &key_env, &env))
            .await
            .map_err(|_| "Could not load the provider key")?
            .map_err(|_| "Could not read the private provider key")
    } else {
        Ok((None, Source::Missing))
    };
    if let Ok((Some(secret), _)) = &access {
        logger.add_secret(secret.clone());
    }

    if let Some(cmd) = &cli.command {
        match cmd {
            Commands::Completions { shell } => {
                let script = generate_completions(shell)?;
                print!("{script}");
                return Ok(());
            }
            Commands::Doctor { json } => {
                let cfg_ok = config_res
                    .as_ref()
                    .is_ok_and(|config| config.validate(std::path::Path::new("CLI")).is_ok());
                let source = access
                    .as_ref()
                    .map_or(Source::Unreadable, |(_, source)| *source);
                let report = run_doctor_with_source(&root, cfg_ok, source);
                if *json {
                    println!(
                        "{}",
                        serde_json::to_string(&report).map_err(|e| e.to_string())?
                    );
                } else {
                    for check in &report.checks {
                        let mark = if check.ok { "ok" } else { "fail" };
                        println!("[{mark}] {}: {}", check.name, check.detail);
                    }
                }
                return Ok(());
            }
            Commands::Usage { .. } => unreachable!("usage handled before provider setup"),
            Commands::Mcp {
                action,
                name,
                target,
            } => {
                let mcp_path = root.join(".mcp.json");
                match action.as_str() {
                    "list" => {
                        for (srv, cfg) in list_mcp_servers(&mcp_path)? {
                            println!("{srv}: {cfg:?}");
                        }
                    }
                    "add" => {
                        let srv = name.as_deref().ok_or("Specify an MCP server name")?;
                        let tgt = target.as_deref().ok_or("Specify a command or URL")?;
                        let cfg = if tgt.starts_with("http://") || tgt.starts_with("https://") {
                            McpServerConfig::Http {
                                url: tgt.to_owned(),
                                headers: BTreeMap::new(),
                            }
                        } else {
                            McpServerConfig::Stdio {
                                command: tgt.to_owned(),
                                args: Vec::new(),
                                env: BTreeMap::new(),
                            }
                        };
                        add_mcp_server(&mcp_path, srv, cfg)?;
                    }
                    "remove" => {
                        let srv = name.as_deref().ok_or("Specify an MCP server name")?;
                        remove_mcp_server(&mcp_path, srv)?;
                    }
                    other => return Err(format!("Unknown MCP action `{other}`")),
                }
                return Ok(());
            }
            Commands::Update => return gitcode::update::run().await,
            Commands::Exec { .. } => {}
        }
    }

    if let Some(budget) = cli.max_budget_usd {
        if !budget.is_finite() || budget <= 0.0 {
            return Err("max-budget-usd must be a finite positive value".into());
        }
        return Err(
            "cannot enforce USD budget without configured provider pricing; request was not sent"
                .into(),
        );
    }
    let mut config = config_res.map_err(|e| e.to_string())?;
    let (secret, _) = access?;
    let plugin_home = home.clone();
    let enabled_plugins = config.plugins.clone();
    let plugin_hooks =
        tokio::task::spawn_blocking(move || gitcode::plugins::load(&plugin_home, &enabled_plugins))
            .await
            .map_err(|_| "Could not load plugins")?
            .map_err(|e| format!("Could not load plugins: {e}"))?;
    config.hooks.extend(plugin_hooks);
    config
        .validate(std::path::Path::new("enabled plugins"))
        .map_err(|e| e.to_string())?;

    if cli.model.is_none() && !env.contains_key("GITCODE_MODEL") {
        if let Some(model) = config.provider.model.as_ref() {
            config.model.clone_from(model);
        }
        match gitcode::model_preferences::get(&home, &config.provider) {
            Ok(Some(model)) => config.model = model,
            Ok(None) => {}
            Err(error) => eprintln!("Could not load the saved model: {error}"),
        }
    }
    let mut prompt = match cli.command {
        Some(Commands::Exec { prompt }) => Some(prompt),
        _ => cli.prompt,
    };
    if prompt.is_none() && !std::io::stdin().is_terminal() {
        let input = tokio::task::spawn_blocking(|| {
            use std::io::Read;
            let mut text = String::new();
            std::io::stdin()
                .take(8 * 1024 * 1024 + 1)
                .read_to_string(&mut text)?;
            Ok::<_, std::io::Error>(text)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        if input.len() > 8 * 1024 * 1024 {
            return Err("stdin exceeds 8 MiB".into());
        }
        let text = if cli.input_format == "stream-json" {
            parse_stream_json_input(&input)?.join("\n")
        } else {
            input
        };
        if !text.trim().is_empty() {
            prompt = Some(text);
        }
    }
    config
        .validate(std::path::Path::new("CLI"))
        .map_err(|e| e.to_string())?;
    let mut client = config.provider.client(secret.clone())?;
    gitcode::effort_preferences::apply(&mut client, &home, &config.model)
        .map_err(|e| format!("cannot load reasoning effort: {e}"))?;
    let mode = if cli.dangerously_skip_permissions {
        Mode::Bypass
    } else {
        Mode::Default
    };
    let mut engine = Engine::new(&root, mode)?;
    for directory in &cli.add_dirs {
        engine.add_workspace(directory)?;
    }
    let additional_roots = engine.additional_roots.clone();
    let mut tools = Tools::with_shell(engine, &config.shell)?;
    tools.set_hooks(config.hooks.clone());
    if let Ok(mut memory) = gitcode::memory::Memory::open(&home, &root) {
        if let Some(secret) = secret {
            memory.add_secret(secret);
        }
        tools.set_memory(memory);
    }
    let shell = tools.shell()?;
    let mut system = cli.system_prompt.unwrap_or_else(|| BASE_PROMPT.into());
    system.push_str(&format!(
        "\nExecution shell: {}. {}",
        shell.name(),
        shell.description()
    ));
    if !additional_roots.is_empty() {
        system.push_str("\nAdditional authorized directories:");
        for directory in additional_roots {
            system.push_str(&format!("\n- {}", directory.display()));
        }
    }
    if let Some(append) = cli.append_system_prompt {
        system.push('\n');
        system.push_str(&append);
    }
    system.push_str(&format!(
        "\nWorkspace: {}. Platform: {}. Language setting: {}.",
        root.display(),
        std::env::consts::OS,
        config.language
    ));
    let session_home = home.clone();
    let session_root = root.clone();
    let resume_id = cli.resume.clone();
    let continue_session = cli.continue_session;
    let (store, session) = tokio::task::spawn_blocking(move || {
        let store = gitcode::session::store::SessionStore::open(&session_home, &session_root)?;
        let session = if let Some(id) = resume_id {
            store.resume(&id)?
        } else if continue_session {
            let listing = store.resumable()?;
            let latest = listing.sessions.first().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "no session to continue")
            })?;
            let session = store.resume(&latest.id)?;
            if let Some(warning) = listing.warning() {
                eprintln!("{warning}. Continuing session {}.", session.id);
            }
            session
        } else {
            store.create_auto(None)?
        };
        Ok::<_, std::io::Error>((store, session))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let memory_home = home.clone();
    let memory_root = root.clone();
    let memory = tokio::task::spawn_blocking(move || {
        gitcode::session::memory::load(&memory_home, &memory_root, &memory_root)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    system.push('\n');
    system.push_str(&memory.text);
    let skill_home = home.clone();
    let skill_root = root.clone();
    let skill_index = tokio::task::spawn_blocking(move || {
        gitcode::extensibility::discover_skills(&skill_home, &skill_root)
            .map(|skills| gitcode::extensibility::format_skill_index(&skills))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    system.push('\n');
    system.push_str(&skill_index);
    let mut agent = Agent {
        client,
        tools,
        model: config.model.clone(),
        system,
        max_turns: config.max_turns,
        max_tokens: config.provider.max_tokens,
        compaction: gitcode::agent::context::Compaction::new(
            config.context_window,
            config.compaction_threshold,
        ),
    };
    // `auto_compact = false` keeps the full conversation until the operator runs
    // `/compact`; the threshold then only affects the manual path.
    agent.compaction.set_automatic(config.auto_compact);
    let checkpoint_store = store.clone();
    let checkpoint_id = session.id.clone();
    if let Ok(Ok(Some(data))) =
        tokio::task::spawn_blocking(move || checkpoint_store.load_compaction(&checkpoint_id)).await
    {
        agent.compaction.restore(&data, &session.messages);
    }
    if let Some(prompt) = prompt {
        let format = OutputFormat::parse(&cli.output_format)?;
        let emit = |event: HeadlessEvent| -> Result<(), String> {
            use std::io::Write;
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{}", event.to_jsonl()?).map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())
        };
        let mut history = session.messages.clone();
        history.push(Message::text(Role::User, prompt));
        let committed = history.len();
        let writer = store.clone();
        let id = session.id.clone();
        let prompt = history.last().cloned().ok_or("missing prompt")?;
        tokio::task::spawn_blocking(move || writer.append(&id, &prompt))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        if format == OutputFormat::StreamJson {
            let init = HeadlessEvent::Init {
                session_id: session.id.clone(),
                model: config.model.clone(),
                provider: config.provider.name.clone(),
                tools: Tools::definitions().into_iter().map(|d| d.name).collect(),
            };
            emit(init)?;
        }
        let checkpoint = gitcode::agent::TurnCheckpoint::new(history.clone());
        let started = std::time::Instant::now();
        let (result, partial, interrupted) = if format == OutputFormat::StreamJson {
            let (sender, mut receiver) = tokio::sync::mpsc::channel(256);
            let running = async {
                let result =
                    run_headless_turn(&mut agent, history, Some(&sender), &checkpoint).await;
                drop(sender);
                result
            };
            let output = async {
                let mut partial = String::new();
                while let Some(event) = receiver.recv().await {
                    let event = match event {
                        gitcode::provider::canonical::Event::TextDelta { text } => {
                            partial.push_str(&text);
                            Some(HeadlessEvent::MessageDelta { text })
                        }
                        gitcode::provider::canonical::Event::ThinkingDelta { text } => {
                            Some(HeadlessEvent::ThinkingDelta { text })
                        }
                        gitcode::provider::canonical::Event::ToolStarted { id, name, input } => {
                            Some(HeadlessEvent::ToolUse { id, name, input })
                        }
                        gitcode::provider::canonical::Event::ToolFinished {
                            id,
                            output,
                            is_error,
                            ..
                        } => Some(HeadlessEvent::ToolResult {
                            tool_use_id: id,
                            content: output,
                            is_error,
                        }),
                        gitcode::provider::canonical::Event::RetryNotice { .. }
                        | gitcode::provider::canonical::Event::ResponseCommitted { .. } => {
                            // Only the active attempt's unconfirmed tail can be
                            // recovered. Prior accepted replies are in the checkpoint.
                            partial.clear();
                            None
                        }
                        _ => None,
                    };
                    if let Some(event) = event {
                        emit(event)?;
                    }
                }
                Ok::<_, String>(partial)
            };
            let ((result, interrupted), emitted) = tokio::join!(running, output);
            (result, emitted?, interrupted)
        } else {
            let (result, interrupted) =
                run_headless_turn(&mut agent, history, None, &checkpoint).await;
            (result, String::new(), interrupted)
        };
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                let recovered = if interrupted {
                    checkpoint.interrupted(&partial)
                } else {
                    checkpoint.failed(&partial)
                };
                let appended = recovered[committed..].to_vec();
                let compacted = agent.compaction.snapshot(&recovered).ok().flatten();
                let id = session.id.clone();
                let store = store.clone();
                tokio::task::spawn_blocking(move || {
                    store.append_many(&id, &appended)?;
                    if let Some(data) = compacted {
                        let _ = store.save_compaction(&id, &data);
                    }
                    Ok::<_, std::io::Error>(())
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
                if matches!(format, OutputFormat::Json | OutputFormat::StreamJson) {
                    emit(HeadlessEvent::Error {
                        error: logger.redact(&error),
                        duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    })?;
                }
                return Err(error);
            }
        };
        let id = session.id.clone();
        let appended = outcome.messages[committed..].to_vec();
        let ledger_home = home.clone();
        let ledger_root = root.clone();
        let ledger_provider = config.provider.name.clone();
        let ledger_model = config.model.clone();
        let request_usage = outcome.request_usage.clone();
        let compacted = agent.compaction.snapshot(&outcome.messages).ok().flatten();
        tokio::task::spawn_blocking(move || {
            store.append_many(&id, &appended)?;
            if let Some(data) = compacted {
                let _ = store.save_compaction(&id, &data);
            }
            // A usage ledger failure must not discard a successful response.
            if let Err(error) = gitcode::usage::record_turn(
                &ledger_home,
                &id,
                &ledger_root,
                &ledger_provider,
                &ledger_model,
                &request_usage,
            ) {
                eprintln!("Could not save usage statistics: {error}");
            }
            Ok::<_, std::io::Error>(())
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        match format {
            OutputFormat::Text => println!("{}", outcome.text),
            OutputFormat::Json | OutputFormat::StreamJson => {
                let res = HeadlessEvent::Result {
                    text: outcome.text,
                    usage: outcome.usage,
                    requests: outcome.requests as usize,
                    duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    is_error: false,
                };
                emit(res)?;
            }
        }
    } else {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return Err("Interactive mode requires a terminal. Use -p \"prompt\" instead".into());
        }
        let cwd = root.display().to_string();
        let permission = match mode {
            Mode::Default => "DEFAULT",
            Mode::AcceptEdits => "ACCEPT EDITS",
            Mode::Plan => "PLAN",
            Mode::Bypass => "BYPASS",
        };
        let branch = GitRepo::discover(&root)
            .and_then(|r| r.status_summary().ok())
            .map(|s| {
                if s.dirty {
                    format!("{}*", s.branch)
                } else {
                    s.branch
                }
            })
            .unwrap_or_else(|| "main".into());
        gitcode::tui::app::run(
            &mut agent,
            gitcode::tui::app::Options {
                model: &config.model,
                provider: &config.provider.name,
                model_provider: &config.provider,
                provider_profiles: &config.providers,
                cwd: &cwd,
                branch: &branch,
                permission,
                no_intro: cli.no_intro || !config.intro,
                mouse_scroll_speed: config.mouse_scroll_speed,
                scroll_animation: config.scroll_animation,
                session: Some((store, session)),
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}
