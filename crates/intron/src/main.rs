use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::json;

use intron_core::auth::{AuthStore, mask_key};
use intron_core::config;
use intron_core::session::Session;
use intron_core::session_index::SessionIndex;
use intron_provider::OpenCodeProvider;
use intron_core::provider::Provider;
use intron_server::{Worker, WorkerOptions};

#[derive(Parser, Debug)]
#[command(name = "intron", version, about = "A scriptable coding harness in Rust and Scheme")]
struct Cli {
    /// One prompt, then exit.
    #[arg(short = 'p', long = "print", alias = "prompt")]
    prompt: Option<String>,

    /// Output format for -p: text or json.
    #[arg(short = 'o', long = "output", default_value = "text")]
    output: String,

    /// Model id, e.g. opencode-go/glm-5.3.
    #[arg(short = 'm', long = "model")]
    model: Option<String>,

    /// Provider: opencode-go or mock.
    #[arg(long = "provider")]
    provider: Option<String>,

    /// Resume a session id.
    #[arg(long = "session")]
    session: Option<String>,

    /// JSON mock script.
    #[arg(long = "script")]
    script: Option<PathBuf>,

    /// Skip init.scm.
    #[arg(long = "no-init")]
    no_init: bool,

    /// Skip skills.
    #[arg(long = "no-skills")]
    no_skills: bool,

    /// Serve JSONL on stdin/stdout instead of drawing the TUI.
    #[arg(long = "rpc")]
    rpc: bool,

    /// Skip project overlays and skills.
    #[arg(long = "safe-mode")]
    safe_mode: bool,

    #[arg(long = "log-level", default_value = "warn")]
    log_level: String,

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
    let level = match cli.log_level.as_str() {
        "trace" => tracing::Level::TRACE,
        "debug" => tracing::Level::DEBUG,
        "info" => tracing::Level::INFO,
        "error" => tracing::Level::ERROR,
        _ => tracing::Level::WARN,
    };
    let _ = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(std::io::stderr)
        .try_init();

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("intron: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(mut cli: Cli) -> intron_core::Result<()> {
    if let Some(command) = cli.command.take() {
        return run_command(command, &cli).await;
    }
    if cli.rpc {
        return Err(intron_core::Error::message(
            "--rpc is not wired yet; the worker has the protocol types, the socket mode lands in the next milestone",
        ));
    }

    let mut options = WorkerOptions {
        cwd: None,
        session_id: cli.session.clone(),
        model: cli.model.clone(),
        provider: cli.provider.clone(),
        mock_script: cli.script.clone(),
        no_init: cli.no_init || cli.safe_mode,
        no_skills: cli.no_skills || cli.safe_mode,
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
    intron_ui::run(worker)
        .await
        .map_err(intron_core::Error::from)
}

async fn run_print_text(worker: Worker, prompt: String) -> intron_core::Result<String> {
    let result = worker.prompt(prompt).await?;
    match result {
        intron_server::PromptResult::Queued => {}
        intron_server::PromptResult::Ran(outcome) => {
            if let Some(message) = outcome.final_message {
                return Ok(message.text());
            }
            if !outcome.message.is_empty() {
                return Ok(outcome.message);
            }
        }
    }
    let messages = worker.messages();
    Ok(messages
        .iter()
        .rev()
        .find(|message| message.role == intron_core::message::Role::Assistant)
        .map(|message| message.text())
        .unwrap_or_default())
}

async fn run_print_json(worker: Worker, prompt: String) -> intron_core::Result<String> {
    let mut events = worker.subscribe();
    let worker_for_run = worker.clone();
    let mut run = tokio::spawn(async move { worker_for_run.prompt(prompt).await });
    let mut lines = Vec::new();
    loop {
        tokio::select! {
            event = events.recv() => {
                match event {
                    Ok(event) => lines.push(serde_json::to_string(&event)?),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            result = &mut run => {
                let _ = result;
                while let Ok(event) = events.try_recv() {
                    lines.push(serde_json::to_string(&event)?);
                }
                break;
            }
        }
    }
    Ok(lines.join("\n"))
}

async fn run_command(command: Command, cli: &Cli) -> intron_core::Result<()> {
    match command {
        Command::Auth { command } => run_auth(command, cli).await,
        Command::Session { command } => run_session(command).await,
        Command::Models => {
            let provider = cli.provider.clone().unwrap_or_else(|| "opencode-go".to_string());
            if provider == "mock" {
                println!("mock/scripted");
                return Ok(());
            }
            let key = AuthStore::new().resolve_key(&provider, None);
            let client = OpenCodeProvider::new(key);
            for model in client
                .list_models()
                .await
                .map_err(|error| error.context("listing models"))?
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
                    .list_models()
                    .await
                    .map_err(|error| error.context("validating the key"))?;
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
            store.forget(&provider)?;
            println!("forgot {provider}");
            Ok(())
        }
        AuthCommand::Import => {
            let count = store.import_from_opencode()?;
            println!("imported {count} API key(s) from OpenCode");
            Ok(())
        }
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
