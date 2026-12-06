use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use serde_json::json;

use intron_core::agent::RunEndReason;
use intron_core::auth::{AuthStore, mask_key};
use intron_core::config;
use intron_core::provider::Provider;
use intron_core::secrets::{resolve_secret, set_secret};
use intron_core::selection::{ModelSelection, canonical_provider};
use intron_core::session::Session;
use intron_core::session_index::SessionIndex;
use intron_core::settings::Settings;
use intron_protocol::{read_value, write_value};
use intron_provider::OpenCodeProvider;
use intron_server::serve::{serve_stdio, serve_unix};
use intron_server::{Worker, WorkerOptions};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::AsyncBufReadExt;
use tokio::net::{UnixListener, UnixStream};

#[derive(Parser, Debug)]
#[command(
    name = "intron",
    version,
    about = "A scriptable coding harness in Rust and Scheme"
)]
struct Cli {
    /// One prompt, then exit.
    #[arg(short = 'p', long = "print", alias = "prompt")]
    prompt: Option<String>,

    /// Output format for -p: text or json.
    #[arg(short = 'o', long = "output", default_value = "text")]
    output: String,

    /// Model id, bare or provider/model, e.g. opencode-go/glm-5.3.
    #[arg(short = 'm', long = "model", global = true)]
    model: Option<String>,

    /// Provider, or provider/model: opencode-go, mock or opencode-go/glm-5.3.
    #[arg(long = "provider", global = true)]
    provider: Option<String>,

    /// Resume a session id.
    #[arg(long = "session", global = true)]
    session: Option<String>,

    /// JSON mock script.
    #[arg(long = "script", global = true)]
    script: Option<PathBuf>,

    /// Maximum turns per run; 0 means no cap.
    #[arg(long = "max-turns", global = true)]
    max_turns: Option<u32>,

    /// Skip init.scm.
    #[arg(long = "no-init", global = true)]
    no_init: bool,

    /// Skip skills.
    #[arg(long = "no-skills", global = true)]
    no_skills: bool,

    /// Serve JSONL on stdin/stdout instead of drawing the TUI.
    #[arg(long = "rpc")]
    rpc: bool,

    /// Skip project overlays and skills.
    #[arg(long = "safe-mode", global = true)]
    safe_mode: bool,

    /// Tracing filter. Defaults to info in the TUI so a slow boot is visible,
    /// and warn elsewhere.
    #[arg(long = "log-level", global = true)]
    log_level: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Credentials.
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Inspect sessions.
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// List provider models.
    Models,
    /// Attach to a running session socket and speak JSONL.
    Attach { session: Option<String> },
    /// Serve one session on its Unix socket.
    Serve {
        #[arg(long)]
        session: Option<String>,
    },
    /// Supervise `intron serve` and restart it on the same session.
    Supervise {
        #[arg(long)]
        session: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum AuthCommand {
    Login {
        #[arg(default_value = "opencode-go")]
        provider: String,
    },
    List,
    Logout {
        provider: String,
    },
    Import,
    /// Store an API key in the system keyring through SecretSpec.
    SetSecret {
        /// Secret name, e.g. tavily or TAVILY_API_KEY.
        name: String,
    },
    /// Check whether a secret resolves from the environment or the keyring.
    SecretStatus {
        /// Secret name, e.g. tavily or TAVILY_API_KEY.
        name: String,
    },
}

#[derive(Subcommand, Debug)]
enum SessionCommand {
    New,
    List,
    Show { id: String },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let tui_mode = cli.command.is_none() && cli.prompt.is_none() && !cli.rpc;
    // A TUI boot can spend a second in scheme-rs before the first frame. Show
    // the progress on the terminal until the frame takes over.
    let level = cli
        .log_level
        .as_deref()
        .unwrap_or(if tui_mode { "info" } else { "warn" });
    let directive = match level {
        "trace" => "trace",
        "debug" => "debug",
        "info" => "info",
        "error" => "error",
        _ => "warn",
    };
    // cranelift logs the whole IR at info level; that would bury the startup
    // steps we are trying to show.
    let filter =
        format!("{directive},arboard=off,wl_clipboard_rs=off,smithay_clipboard=off,cranelift=off");
    let tui_log = tui_mode.then(intron_ui::TuiLog::open);
    if let Some(log) = &tui_log {
        let writer = Arc::clone(log);
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_ansi(false)
            .with_writer(move || intron_ui::LogWriter::new(Arc::clone(&writer)))
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_writer(std::io::stderr)
            .try_init();
    }

    match run(cli, tui_log).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("intron: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(mut cli: Cli, tui_log: Option<Arc<intron_ui::TuiLog>>) -> intron_core::Result<()> {
    if let Some(command) = cli.command.take() {
        return run_command(command, &cli).await;
    }
    if cli.rpc {
        let worker = Worker::new(WorkerOptions {
            cwd: Some(std::env::current_dir()?),
            session_id: cli.session.clone(),
            model: cli.model.clone(),
            provider: cli.provider.clone(),
            mock_script: cli.script.clone(),
            no_init: cli.no_init || cli.safe_mode,
            no_skills: cli.no_skills || cli.safe_mode,
            max_turns: cli.max_turns,
        })
        .await?;
        let shutdown = Arc::new(AtomicBool::new(false));
        return serve_stdio(worker, shutdown).await;
    }

    let mut options = WorkerOptions {
        cwd: None,
        session_id: cli.session.clone(),
        model: cli.model.clone(),
        provider: cli.provider.clone(),
        mock_script: cli.script.clone(),
        no_init: cli.no_init || cli.safe_mode,
        no_skills: cli.no_skills || cli.safe_mode,
        max_turns: cli.max_turns,
    };
    if let Some(prompt) = cli.prompt.clone() {
        let worker = Worker::new(options).await?;
        let final_text = if cli.output == "json" {
            run_print_json(worker, prompt).await?
        } else {
            run_print_text(worker, prompt).await?
        };
        println!("{final_text}");
        return Ok(());
    }
    options.cwd = Some(std::env::current_dir()?);
    let worker = Worker::new(options).await?;
    config::ensure_dir(&config::runtime_dir())?;
    let path = config::socket_path_for(&worker.session_id());
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    let shutdown = Arc::new(AtomicBool::new(false));
    tokio::spawn(serve_unix(
        listener,
        worker.clone(),
        shutdown.clone(),
        path.clone(),
    ));
    let log = tui_log.expect("TUI mode creates a log sink");
    let outcome = intron_ui::run(worker, log).await;
    shutdown.store(true, Ordering::Relaxed);
    let _ = std::fs::remove_file(&path);
    outcome.map_err(intron_core::Error::from)
}

async fn run_print_text(worker: Worker, prompt: String) -> intron_core::Result<String> {
    let result = worker.prompt(prompt).await?;
    if let intron_server::PromptResult::Ran(outcome) = &result {
        if let Some(error) = run_error(outcome) {
            return Err(error);
        }
        if let Some(message) = &outcome.final_message {
            return Ok(message.answer_text());
        }
        if !outcome.message.is_empty() {
            return Ok(outcome.message.clone());
        }
    }
    let messages = worker.messages();
    Ok(messages
        .iter()
        .rev()
        .find(|message| message.role == intron_core::message::Role::Assistant)
        .map(|message| message.answer_text())
        .unwrap_or_default())
}

async fn run_print_json(worker: Worker, prompt: String) -> intron_core::Result<String> {
    let mut events = worker.subscribe();
    let worker_for_run = worker.clone();
    let mut run = tokio::spawn(async move { worker_for_run.prompt(prompt).await });
    let mut lines = Vec::new();
    let prompt_result = loop {
        tokio::select! {
            event = events.recv() => {
                match event {
                    Ok(event) => lines.push(serde_json::to_string(&event)?),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break None,
                }
            }
            result = &mut run => {
                while let Ok(event) = events.try_recv() {
                    lines.push(serde_json::to_string(&event)?);
                }
                break Some(
                    result
                        .map_err(|error| intron_core::Error::message(format!("prompt task failed: {error}")))??,
                );
            }
        }
    };
    if let Some(intron_server::PromptResult::Ran(outcome)) = &prompt_result
        && let Some(error) = run_error(outcome)
    {
        return Err(error);
    }
    Ok(lines.join("\n"))
}

fn run_error(outcome: &intron_agent::RunOutcome) -> Option<intron_core::Error> {
    if outcome.reason != RunEndReason::Error {
        return None;
    }
    let message = outcome
        .final_message
        .as_ref()
        .map(|message| message.text())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| outcome.message.clone());
    Some(intron_core::Error::message(message))
}

async fn run_command(command: Command, cli: &Cli) -> intron_core::Result<()> {
    match command {
        Command::Auth { command } => run_auth(command, cli).await,
        Command::Session { command } => run_session(command).await,
        Command::Attach { session } => run_attach(session, cli).await,
        Command::Serve { session } => run_serve(session, cli).await,
        Command::Supervise { session } => run_supervise(session, cli).await,
        Command::Models => {
            let defaults = Settings::default();
            let selection = ModelSelection::resolve(
                cli.provider.as_deref(),
                cli.model.as_deref(),
                &defaults.provider,
                &defaults.model,
            )?;
            let provider = selection.provider;
            if provider == "mock" {
                println!("mock/scripted");
                return Ok(());
            }
            let key = AuthStore::new().resolve_key(&provider, None);
            let client = OpenCodeProvider::new(key);
            for model in client
                .list_models()
                .await
                .map_err(|error| error.context(format!("listing models for {provider}")))?
            {
                println!("{model}");
            }
            Ok(())
        }
    }
}

async fn run_auth(command: AuthCommand, _cli: &Cli) -> intron_core::Result<()> {
    let store = AuthStore::new();
    match command {
        AuthCommand::Login { provider } => {
            let provider = canonical_provider(&provider).to_string();
            if provider.is_empty() {
                return Err(intron_core::Error::message("empty provider"));
            }
            eprint!("API key for {provider}: ");
            let _ = std::io::stderr().flush();
            let mut key = String::new();
            std::io::stdin().read_line(&mut key)?;
            let key = key.trim().to_string();
            if key.is_empty() {
                return Err(intron_core::Error::message("empty key"));
            }
            if provider == "opencode-go" {
                let client = OpenCodeProvider::new(Some(key.clone()));
                client
                    .validate_key()
                    .await
                    .map_err(|error| error.context(format!("validating the key for {provider}")))?;
            }
            store.store_key(&provider, &key)?;
            println!("stored {provider} in {}", store.path().display());
            Ok(())
        }
        AuthCommand::List => {
            let entries = store.read();
            if entries.is_empty() {
                println!("no credentials in {}", store.path().display());
            }
            for (provider, entry) in entries {
                println!(
                    "{provider}\t{}\t{}",
                    mask_key(&entry.key),
                    entry.validated_at
                );
            }
            Ok(())
        }
        AuthCommand::Logout { provider } => {
            let provider = canonical_provider(&provider);
            store.forget(provider)?;
            println!("forgot {provider}");
            Ok(())
        }
        AuthCommand::Import => {
            let count = store.import_from_opencode()?;
            println!("imported {count} API key(s) from OpenCode");
            Ok(())
        }
        AuthCommand::SetSecret { name } => {
            let name = normalized_secret_name(&name)?;
            eprint!("value for {name} (read from stdin): ");
            let _ = std::io::stderr().flush();
            let mut value = String::new();
            std::io::stdin().read_to_string(&mut value)?;
            let value = value.trim();
            if value.is_empty() {
                return Err(intron_core::Error::message(format!(
                    "empty value for {name}"
                )));
            }
            set_secret(&name, value)?;
            println!("stored {name} in the system keyring");
            Ok(())
        }
        AuthCommand::SecretStatus { name } => {
            let name = normalized_secret_name(&name)?;
            match resolve_secret(&name)? {
                Some(_) => println!("found {name}"),
                None => {
                    println!("missing {name}");
                    println!("next: intron auth set-secret {}", secret_hint_name(&name));
                }
            }
            Ok(())
        }
    }
}

/// Map a friendly name to the name SecretSpec declares.
///
/// `tavily` and `tavily-api-key` both mean `TAVILY_API_KEY`; anything else is
/// uppercased with runs of punctuation collapsed to one underscore.
fn normalized_secret_name(name: &str) -> intron_core::Result<String> {
    let normalized = name.trim().to_ascii_lowercase();
    let key = match normalized.as_str() {
        "tavily" | "tavily-api-key" => "TAVILY_API_KEY".to_string(),
        _ => {
            let mut key = String::new();
            let mut underscore = false;
            for character in normalized.chars() {
                if character.is_ascii_alphanumeric() {
                    key.push(character.to_ascii_uppercase());
                    underscore = false;
                } else if !underscore && !key.is_empty() {
                    key.push('_');
                    underscore = true;
                }
            }
            while key.ends_with('_') {
                key.pop();
            }
            key
        }
    };
    if key.is_empty() {
        return Err(intron_core::Error::message(
            "empty secret name; try `tavily` or `TAVILY_API_KEY`",
        ));
    }
    Ok(key)
}

/// A short name that `set-secret` maps back to the same declaration.
fn secret_hint_name(key: &str) -> String {
    match key {
        "TAVILY_API_KEY" => "tavily".to_string(),
        _ => key.to_ascii_lowercase(),
    }
}

async fn run_session(command: SessionCommand) -> intron_core::Result<()> {
    match command {
        SessionCommand::New => {
            config::ensure_layout()?;
            let cwd = std::env::current_dir()?;
            let mut index = SessionIndex::load()?;
            let info = index.create("scratchpad", cwd.clone());
            index.save()?;
            let path = SessionIndex::path_for(&info.id);
            Session::create(&path, info.id.clone(), cwd.display().to_string())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"id": info.id, "file": path}))?
            );
            Ok(())
        }
        SessionCommand::List => {
            let index = SessionIndex::load()?;
            for info in index.list() {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "id": info.id,
                        "projectId": info.project_id,
                        "title": info.title,
                        "updatedAt": info.updated_at,
                        "startDirectory": info.start_directory,
                    }))?
                );
            }
            Ok(())
        }
        SessionCommand::Show { id } => {
            let path = SessionIndex::path_for(&id);
            let session = Session::open(&path)?;
            println!("{}", serde_json::to_string_pretty(&session.header)?);
            for entry in session.path_entries() {
                println!("{}", serde_json::to_string(&entry)?);
            }
            Ok(())
        }
    }
}

async fn run_attach(session: Option<String>, _cli: &Cli) -> intron_core::Result<()> {
    let path = match session {
        Some(id) => config::socket_path_for(&id),
        None => newest_socket()?,
    };
    let stream = UnixStream::connect(&path).await.map_err(|error| {
        intron_core::Error::message(format!("cannot connect to {}: {error}", path.display()))
    })?;
    let (read, mut write) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(read);
    for kind in ["get_state", "get_messages"] {
        let command = json!({"id": intron_core::util::new_id(), "type": kind});
        write_value(&mut write, &command).await?;
    }
    let mut stdin = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            line = stdin.next_line() => {
                match line? {
                    Some(line) => {
                        let line = line.trim();
                        if line.is_empty() { continue; }
                        if line == "/quit" || line == "/exit" { break; }
                        let kind = if line.starts_with('/') { "steer" } else { "prompt" };
                        let command = json!({
                            "id": intron_core::util::new_id(),
                            "type": kind,
                            "message": line,
                        });
                        write_value(&mut write, &command).await?;
                    }
                    None => break,
                }
            }
            value = read_value(&mut reader) => {
                match value? {
                    Some(value) => println!("{}", serde_json::to_string(&value)?),
                    None => break,
                }
            }
        }
    }
    Ok(())
}

fn newest_socket() -> intron_core::Result<PathBuf> {
    let dir = config::runtime_dir();
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&dir)?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "sock")
            {
                let modified = entry.metadata().and_then(|meta| meta.modified()).ok()?;
                Some((modified, path))
            } else {
                None
            }
        })
        .collect();
    candidates.sort();
    candidates.pop().map(|(_, path)| path).ok_or_else(|| {
        intron_core::Error::message(format!("no session socket in {}", dir.display()))
    })
}

async fn run_serve(session: Option<String>, cli: &Cli) -> intron_core::Result<()> {
    let worker = Worker::new(WorkerOptions {
        cwd: Some(std::env::current_dir()?),
        session_id: session,
        model: cli.model.clone(),
        provider: cli.provider.clone(),
        mock_script: cli.script.clone(),
        no_init: cli.no_init || cli.safe_mode,
        no_skills: cli.no_skills || cli.safe_mode,
        max_turns: cli.max_turns,
    })
    .await?;
    config::ensure_dir(&config::runtime_dir())?;
    let path = config::socket_path_for(&worker.session_id());
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    eprintln!(
        "intron serve: session {} on {}",
        worker.session_id(),
        path.display()
    );
    let shutdown = Arc::new(AtomicBool::new(false));
    let server = tokio::spawn(serve_unix(listener, worker, shutdown.clone(), path.clone()));
    let _ = tokio::signal::ctrl_c().await;
    shutdown.store(true, Ordering::Relaxed);
    let _ = server.await;
    let _ = std::fs::remove_file(&path);
    Ok(())
}

async fn run_supervise(session: Option<String>, cli: &Cli) -> intron_core::Result<()> {
    let session = session.unwrap_or_else(intron_core::util::new_session_id);
    let binary = std::env::current_exe()?;
    let mut options = intron_supervisor::SuperviseOptions::new(binary, session);
    if let Some(provider) = &cli.provider {
        options.base_args.push("--provider".to_string());
        options.base_args.push(provider.clone());
    }
    if let Some(model) = &cli.model {
        options.base_args.push("--model".to_string());
        options.base_args.push(model.clone());
    }
    if let Some(script) = &cli.script {
        options.base_args.push("--script".to_string());
        options.base_args.push(script.display().to_string());
    }
    intron_supervisor::supervise(options).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly_secret_names_map_to_the_manifest_declaration() {
        for input in [
            "tavily",
            "Tavily",
            "TAVILY",
            "tavily-api-key",
            "TAVILY_API_KEY",
        ] {
            assert_eq!(
                normalized_secret_name(input).expect("name"),
                "TAVILY_API_KEY",
                "{input}"
            );
        }
        assert_eq!(
            normalized_secret_name("my custom key").expect("name"),
            "MY_CUSTOM_KEY"
        );
        assert_eq!(
            normalized_secret_name("--weird--name--").expect("name"),
            "WEIRD_NAME"
        );
        assert!(normalized_secret_name("  ").is_err());
        assert_eq!(secret_hint_name("TAVILY_API_KEY"), "tavily");
    }
}
