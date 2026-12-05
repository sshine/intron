//! The promptui terminal interface.

use std::collections::HashMap;
use std::io;
use std::time::Duration;

use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use futures::StreamExt;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Widget};
use tokio::sync::{broadcast, mpsc};
use tokio::time::interval;

use intron_core::event::{AgentEvent, MessageUpdate};
use intron_core::selection::ModelChoice;
use intron_core::tool::ToolResult;
use intron_server::Worker;
use promptui_core::input::Input;
use promptui_core::selection::Position;
use promptui_core::theme::Theme;
use promptui_core::widgets::command_popup::{CommandCompletion, CommandPopup, CommandSpec};
use promptui_core::widgets::message_list::{ContentBlock, Message as UiMessage, MessageList, Role};
use promptui_core::widgets::popup::{Popup, PopupAction, PopupEntry, PopupPlacement};
use promptui_core::widgets::scroll_box::ScrollBox;
use promptui_core::widgets::spinner::{Spinner, SpinnerStyle};
use promptui_core::widgets::text_field::{TextField, TextFieldAction};
use promptui_core::widgets::truncated_block::TruncatedBlock;

pub struct App {
    worker: Worker,
    theme: Theme,
    messages: MessageList,
    scroll: ScrollBox,
    input: TextField,
    spinner: Spinner,
    events: broadcast::Receiver<AgentEvent>,
    busy: bool,
    should_quit: bool,
    activity: String,
    model: String,
    session_id: String,
    cwd: String,
    usage: u64,
    assistant_index: Option<usize>,
    assistant_text: String,
    tool_indices: HashMap<String, usize>,
    tool_args: HashMap<String, String>,
    scheme_status: Vec<(u8, String, String)>,
    scheme_panes: Vec<(String, Vec<String>)>,
    last_refresh: std::time::Instant,
    repl_tx: mpsc::UnboundedSender<String>,
    repl_rx: mpsc::UnboundedReceiver<String>,
    command_popup: CommandPopup,
    scheme_generation: u64,
    model_picker: Option<Popup<PopupEntry>>,
    model_tx: mpsc::UnboundedSender<Result<Vec<ModelChoice>, String>>,
    model_rx: mpsc::UnboundedReceiver<Result<Vec<ModelChoice>, String>>,
}

impl App {
    pub fn new(worker: Worker) -> Self {
        let theme = Theme::default();
        let mut input = TextField::new(theme);
        input.set_padding(promptui_core::widgets::padding::Padding::uniform(0));
        input.set_min_height(1);
        input.set_max_height(8);
        let session_id = worker.session_id();
        let model = worker.model();
        let state = worker.state_json();
        let cwd = state
            .get("cwd")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        let (repl_tx, repl_rx) = mpsc::unbounded_channel();
        let (model_tx, model_rx) = mpsc::unbounded_channel();
        let scheme_generation = worker.scheme().host.generation();
        let command_popup = CommandPopup::new(
            theme,
            merge_commands(builtin_commands(), scheme_commands(&worker)),
        );
        let mut messages = MessageList::new(theme);
        messages.push(UiMessage::plain(
            Role::System,
            "intron · type a prompt, /help for commands, ,expr for Scheme",
        ));
        Self {
            events: worker.subscribe(),
            worker,
            theme,
            messages,
            scroll: ScrollBox::new(),
            input,
            spinner: Spinner::new(SpinnerStyle::BREATHING_DOT),
            busy: false,
            should_quit: false,
            activity: "ready".to_string(),
            model,
            session_id,
            cwd,
            usage: 0,
            assistant_index: None,
            assistant_text: String::new(),
            tool_indices: HashMap::new(),
            tool_args: HashMap::new(),
            scheme_status: Vec::new(),
            scheme_panes: Vec::new(),
            last_refresh: std::time::Instant::now(),
            repl_tx,
            repl_rx,
            command_popup,
            scheme_generation,
            model_picker: None,
            model_tx,
            model_rx,
        }
    }

    pub async fn run(mut self) -> io::Result<()> {
        let mut terminal = ratatui::init();
        let _ = execute!(io::stdout(), EnableMouseCapture);
        let mut events = crossterm::event::EventStream::new();
        let mut ticker = interval(Duration::from_millis(66));
        let result = loop {
            if self.last_refresh.elapsed() > Duration::from_millis(400) {
                self.refresh_scheme().await;
                self.last_refresh = std::time::Instant::now();
            }
            if let Err(error) = self.draw(&mut terminal) {
                break Err(error);
            }
            tokio::select! {
                terminal_event = events.next() => {
                    match terminal_event {
                        Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                            self.on_key(key);
                        }
                        Some(Ok(Event::Paste(text))) => {
                            let _ = self.input.insert_str(&text.replace('\r', "\n"));
                            self.sync_command_popup();
                        }
                        Some(Ok(_)) => {}
                        Some(Err(error)) => break Err(error),
                        None => break Ok(()),
                    }
                }
                event = self.events.recv() => {
                    if let Ok(event) = event {
                        self.on_agent_event(event);
                    }
                }
                Some(note) = self.repl_rx.recv() => {
                    self.note(note);
                }
                Some(result) = self.model_rx.recv() => {
                    self.on_models_listed(result);
                }
                _ = ticker.tick() => {
                    self.spinner.tick();
                    if self.busy {
                        self.activity = format!("{} thinking", self.spinner.frame());
                    }
                }
            }
            if self.should_quit {
                break Ok(());
            }
        };
        let _ = execute!(io::stdout(), DisableMouseCapture);
        ratatui::restore();
        result
    }

    fn draw(&mut self, terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
        terminal.draw(|frame| {
            let area = frame.area();
            let input_height = self.input.required_height(area.width).max(2);
            let pane_height = self.pane_height();
            let chunks = Layout::vertical([
                Constraint::Min(3),
                Constraint::Length(pane_height),
                Constraint::Length(2),
                Constraint::Length(input_height),
            ])
            .split(area);

            frame.render_widget(
                ratatui::widgets::Block::default().style(Style::default().bg(self.theme.bg)),
                area,
            );
            self.scroll
                .render(chunks[0], frame.buffer_mut(), &self.messages);
            if pane_height > 0 {
                self.render_panes(chunks[1], frame.buffer_mut());
            }
            self.render_status(chunks[2], frame.buffer_mut());
            (&self.input).render(chunks[3], frame.buffer_mut());
            // The overlay sits above the status and input rows, so neither is
            // ever covered by the palette or the model picker.
            let anchor = Rect {
                y: chunks[2].y,
                ..chunks[3]
            };
            if let Some(picker) = self.model_picker.as_mut() {
                picker.render(anchor, area, frame.buffer_mut());
            } else if self.command_popup.is_visible() {
                self.command_popup.render(anchor, area, frame.buffer_mut());
            }
            if let Some(position) = self.input.cursor_position(chunks[3]) {
                frame.set_cursor_position(position);
            }
        })?;
        Ok(())
    }

    fn render_status(&self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 {
            return;
        }
        let theme = self.theme;
        let path = shorten_home(&self.cwd);
        let scheme_right = self.status_right(1);
        let right_text = if scheme_right.is_empty() {
            format!("{} ", self.model)
        } else {
            format!("{} · {} ", self.model, scheme_right)
        };
        let right_width = display_width(&right_text);
        let scheme_left = self.status_left(1);
        let mut left_text = if scheme_left.is_empty() {
            format!(" {path}  ·  {}", self.session_id)
        } else {
            format!(" {path}  ·  {}  ·  {}", self.session_id, scheme_left)
        };
        if display_width(&left_text) + right_width >= area.width as usize {
            left_text = format!(" {path}");
        }
        let max_left = (area.width as usize).saturating_sub(right_width + 1);
        left_text = truncate_width(&left_text, max_left);
        let left = Line::from(Span::styled(
            left_text,
            Style::default()
                .fg(theme.primary)
                .add_modifier(Modifier::BOLD),
        ));
        let right = Line::from(Span::styled(
            right_text,
            Style::default().fg(theme.secondary),
        ));
        let row1 = Rect { height: 1, ..area };
        Paragraph::new(left)
            .alignment(Alignment::Left)
            .style(Style::default().bg(theme.bg))
            .render(row1, buf);
        Paragraph::new(right)
            .alignment(Alignment::Right)
            .style(Style::default().bg(theme.bg))
            .render(row1, buf);

        let activity = if self.busy {
            format!("{} {}", self.spinner.frame(), self.activity)
        } else {
            self.activity.clone()
        };
        let scheme_right2 = self.status_right(2);
        let right2_text = if scheme_right2.is_empty() {
            "intron ".to_string()
        } else {
            format!("{scheme_right2} · intron ")
        };
        let right2_width = display_width(&right2_text);
        let scheme_left2 = self.status_left(2);
        let mut left2_text = if scheme_left2.is_empty() {
            format!(" {activity}  ·  {} tokens", self.usage)
        } else {
            format!(" {scheme_left2}  ·  {activity}  ·  {} tokens", self.usage)
        };
        let max_left2 = (area.width as usize).saturating_sub(right2_width + 1);
        left2_text = truncate_width(&left2_text, max_left2);
        let left2 = Line::from(Span::styled(
            left2_text,
            Style::default().fg(if self.busy {
                theme.warning
            } else {
                theme.success
            }),
        ));
        let right2 = Line::from(Span::styled(
            right2_text,
            Style::default().fg(theme.text_muted),
        ));
        let row2 = Rect {
            y: area.y + 1,
            height: 1,
            ..area
        };
        Paragraph::new(left2)
            .style(Style::default().bg(theme.bg))
            .render(row2, buf);
        Paragraph::new(right2)
            .alignment(Alignment::Right)
            .style(Style::default().bg(theme.bg))
            .render(row2, buf);
    }

    fn on_key(&mut self, key: crossterm::event::KeyEvent) {
        // A visible overlay owns its navigation and acceptance keys before
        // Scheme bindings, history or cursor movement can see them.
        if self.handle_overlay_key(key) {
            self.refresh_input_style();
            return;
        }
        if let Some(name) = key_name(key) {
            let scheme = self.worker.scheme();
            let bound = scheme
                .host
                .keys
                .read()
                .map(|keys| keys.iter().any(|entry| entry.key == name))
                .unwrap_or(false);
            if bound {
                let tx = self.repl_tx.clone();
                tokio::spawn(async move {
                    if let Some(Ok(text)) = scheme.run_key(&name).await {
                        let _ = tx.send(text);
                    }
                });
                return;
            }
        }
        let modifiers = key.modifiers;
        if modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => {
                    if self.busy {
                        self.worker.abort();
                        self.activity = "aborting".to_string();
                    } else if !self.input.content().is_empty() {
                        self.input.clear();
                    } else {
                        self.should_quit = true;
                    }
                    return;
                }
                KeyCode::Char('x') => {
                    self.should_quit = true;
                    return;
                }
                _ => {}
            }
        }
        let input = Input::from(key);
        match input {
            Input::PageUp => self.scroll.page_up(),
            Input::PageDown => self.scroll.page_down(),
            _ => {
                if let TextFieldAction::Submit(text) = self.input.input(input) {
                    self.input.clear();
                    self.submit(text);
                }
            }
        }
        self.sync_command_popup();
        self.refresh_input_style();
    }

    fn refresh_input_style(&mut self) {
        let content = self.input.content();
        let color = if content.starts_with('/') {
            self.theme.secondary
        } else if content.starts_with(',') {
            self.theme.info
        } else {
            self.theme.primary
        };
        self.input.set_border_color(color);
    }

    /// Route a key to whichever overlay is visible. Returns whether it was
    /// consumed; unhandled keys fall through to normal text editing.
    fn handle_overlay_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return false;
        }
        let input = Input::from(key);
        if self.model_picker.is_some() {
            return self.handle_model_picker_key(input);
        }
        if self.command_popup.is_visible() {
            return handle_command_popup_input(&mut self.input, &mut self.command_popup, input);
        }
        false
    }

    fn handle_model_picker_key(&mut self, input: Input) -> bool {
        let Some(mut picker) = self.model_picker.take() else {
            return false;
        };
        match input {
            Input::Up
            | Input::Down
            | Input::PageUp
            | Input::PageDown
            | Input::Home
            | Input::End => {
                picker.handle_input(input);
                self.model_picker = Some(picker);
                true
            }
            Input::Enter | Input::Tab => {
                let accepted = matches!(picker.handle_input(input), PopupAction::Accept(_));
                if accepted && let Some(id) = model_selection_target(&picker) {
                    self.accept_model(id);
                    return true;
                }
                self.model_picker = Some(picker);
                false
            }
            Input::Esc => {
                picker.handle_input(input);
                true
            }
            _ => {
                self.model_picker = Some(picker);
                false
            }
        }
    }

    fn accept_model(&mut self, id: String) {
        match self.worker.select_model(&id) {
            Ok(selection) => {
                self.model = selection.model.clone();
                self.note(format!(
                    "model = {} (provider {})",
                    selection.model, selection.provider
                ));
            }
            Err(error) => self.note(format!("!! {error}")),
        }
        if !self.busy {
            self.activity = "ready".to_string();
        }
    }

    fn open_model_picker(&mut self) {
        self.command_popup.popup_mut().close();
        let worker = self.worker.clone();
        let tx = self.model_tx.clone();
        tokio::spawn(async move {
            let result = worker
                .list_models()
                .await
                .map_err(|error| error.to_string());
            let _ = tx.send(result);
        });
        self.activity = "loading models".to_string();
    }

    fn on_models_listed(&mut self, result: Result<Vec<ModelChoice>, String>) {
        if !self.busy {
            self.activity = "ready".to_string();
        }
        match result {
            Ok(models) if models.is_empty() => self.note(format!(
                "no models for provider {}",
                self.worker.provider_name()
            )),
            Ok(models) => {
                self.model_picker = Some(model_picker(self.theme, models));
            }
            Err(error) => self.note(format!("could not list models: {error}")),
        }
    }

    fn sync_command_popup(&mut self) {
        if self.model_picker.is_some() {
            self.command_popup.popup_mut().close();
            return;
        }
        let content = self.input.content();
        self.command_popup.sync_from_input(&content);
    }

    fn sync_command_catalog(&mut self) {
        let generation = self.worker.scheme().host.generation();
        if generation == self.scheme_generation {
            return;
        }
        self.scheme_generation = generation;
        let commands = merge_commands(builtin_commands(), scheme_commands(&self.worker));
        self.command_popup.set_commands(commands);
        self.sync_command_popup();
    }

    fn submit(&mut self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if let Some(command) = text.strip_prefix('/') {
            self.command(command.trim());
            return;
        }
        if let Some(source) = text.strip_prefix('@') {
            let source = source.trim().to_string();
            self.eval_scheme(format!(",{source}"));
            return;
        }
        if text.starts_with(",recap") {
            let recap = self.worker.recap_text();
            self.note(recap);
            return;
        }
        if text.starts_with(",rollout") {
            self.note("rollout is not wired in this build; run `intron supervise --session <id>` for restart supervision");
            return;
        }
        if text.starts_with(',') {
            self.eval_scheme(text);
            return;
        }
        self.messages
            .push(UiMessage::plain(Role::User, text.clone()));
        self.scroll.scroll_to_bottom();
        self.busy = true;
        self.activity = "thinking".to_string();
        let worker = self.worker.clone();
        tokio::spawn(async move {
            if let Err(error) = worker.prompt(text).await {
                tracing::error!(%error, "prompt failed");
            }
        });
    }

    fn eval_scheme(&mut self, source: String) {
        let worker = self.worker.clone();
        let tx = self.repl_tx.clone();
        let shown = source.clone();
        tokio::spawn(async move {
            let result = worker.eval(&source).await;
            let text = if result.ok {
                format!("=> {}", result.repr)
            } else {
                format!("!! {}", result.error.unwrap_or_default())
            };
            let _ = tx.send(text);
        });
        self.messages.push(UiMessage::plain(Role::System, shown));
    }

    fn command(&mut self, command: &str) {
        let (name, rest) = match command.split_once(char::is_whitespace) {
            Some((name, rest)) => (name, rest.trim()),
            None => (command, ""),
        };
        {
            let scheme = self.worker.scheme();
            let bound = scheme
                .host
                .commands
                .read()
                .map(|commands| commands.iter().any(|entry| entry.name == name))
                .unwrap_or(false);
            if bound {
                let tx = self.repl_tx.clone();
                let name = name.to_string();
                let rest = rest.to_string();
                tokio::spawn(async move {
                    let text = match scheme.run_command(&name, &rest).await {
                        Some(Ok(text)) => format!("=> {text}"),
                        Some(Err(error)) => format!("!! {error}"),
                        None => format!("no such command: {name}"),
                    };
                    let _ = tx.send(text);
                });
                return;
            }
        }
        match name {
            "quit" | "q" => self.should_quit = true,
            "help" => self.note(
                "/help /quit /clear /model [NAME] /provider NAME /abort /tools /skills /session /recap\n\
                 ,expr evaluates Scheme in the worker; ,@expr targets the worker explicitly",
            ),
            "clear" => {
                self.messages = MessageList::new(self.theme);
                self.assistant_index = None;
            }
            "model" if rest.is_empty() => self.open_model_picker(),
            "model" => match self.worker.select_model(rest) {
                Ok(selection) => {
                    self.model = selection.model.clone();
                    self.note(format!(
                        "model = {} (provider {})",
                        selection.model, selection.provider
                    ));
                }
                Err(error) => self.note(format!("!! {error}")),
            },
            "provider" if !rest.is_empty() => match self.worker.select_provider(rest) {
                Ok(selection) => {
                    self.model = selection.model.clone();
                    self.note(format!(
                        "provider = {}; model = {}",
                        selection.provider, selection.model
                    ));
                    self.list_provider_models();
                }
                Err(error) => self.note(format!("!! {error}")),
            },
            "provider" => self.note("/provider NAME, e.g. /provider opencode-go"),
            "abort" => {
                self.worker.abort();
                self.activity = "aborting".to_string();
            }
            "tools" => {
                let names = self.worker.tools().names().join(", ");
                self.note(format!("tools: {names}"));
            }
            "skills" => {
                let skills = self.worker.skills();
                let names = skills
                    .skills
                    .iter()
                    .map(|skill| skill.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                self.note(format!("skills: {names}"));
            }
            "session" => {
                self.note(format!(
                    "session {} at {}",
                    self.session_id,
                    self.worker
                        .session_file()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "unknown".to_string())
                ));
            }
            "recap" => {
                let facts = intron_core::recap::RecapFacts::from_path(
                    &self
                        .worker
                        .messages()
                        .iter()
                        .cloned()
                        .map(|message| intron_core::session::Entry::message("x", None, message))
                        .collect::<Vec<_>>(),
                );
                self.note(facts.sentence());
            }
            "" => {}
            other => self.note(format!("unknown command: /{other}")),
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        self.messages
            .push(UiMessage::plain(Role::System, text.into()));
        self.scroll.scroll_to_bottom();
    }

    fn list_provider_models(&self) {
        let worker = self.worker.clone();
        let tx = self.repl_tx.clone();
        tokio::spawn(async move {
            let provider = worker.provider_name();
            let note = match worker.list_models().await {
                Ok(models) if models.is_empty() => {
                    format!("no models for provider {provider}")
                }
                Ok(models) => {
                    let mut lines = vec![format!("models for {provider}:")];
                    for model in models {
                        let marker = if model.current { "*" } else { " " };
                        lines.push(format!("{marker} {}", model.id));
                    }
                    lines.join("\n")
                }
                Err(error) => format!("could not list models for {provider}: {error}"),
            };
            let _ = tx.send(note);
        });
    }

    fn on_agent_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::AgentStart { .. } => {
                self.busy = true;
                self.activity = "thinking".to_string();
            }
            AgentEvent::TurnStart { .. } => {
                self.activity = "thinking".to_string();
                self.assistant_index = None;
                self.assistant_text.clear();
            }
            AgentEvent::MessageStart { .. } => {}
            AgentEvent::MessageUpdate { update, .. } => self.on_update(update),
            AgentEvent::MessageEnd { message } => {
                if message.role == intron_core::message::Role::Assistant {
                    let text = message.text();
                    if !text.is_empty() {
                        self.set_assistant_text(&text);
                    }
                    if let Some(usage) = message.usage {
                        self.usage = usage.output;
                    }
                }
                self.scroll.scroll_to_bottom();
            }
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                name,
                arguments,
            } => {
                let text = format!("{name} {}", compact_json(&arguments));
                if let Some(index) = self.tool_indices.get(&tool_call_id).copied() {
                    if let Some(ContentBlock::ToolCall { content, .. }) =
                        self.messages.block_mut(index)
                    {
                        content.set_content(Text::from(text.clone()));
                    }
                } else {
                    let block =
                        TruncatedBlock::new(self.theme, Text::from(text.clone())).max_lines(6);
                    self.messages.push_block(ContentBlock::ToolCall {
                        name: name.clone(),
                        content: block,
                    });
                    let index = self.messages.len().saturating_sub(1);
                    self.tool_indices.insert(tool_call_id.clone(), index);
                }
                self.tool_args.insert(tool_call_id, text);
                self.activity = format!("running {name}");
                self.scroll.scroll_to_bottom();
            }
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                name,
                result,
                duration_ms,
            } => {
                let index = self.tool_indices.remove(&tool_call_id);
                let text = tool_text(&name, &result, duration_ms);
                if let Some(index) = index
                    && let Some(ContentBlock::ToolCall { content, .. }) =
                        self.messages.block_mut(index)
                {
                    content.set_content(Text::from(text));
                } else {
                    self.note(text);
                }
                self.scroll.scroll_to_bottom();
            }
            AgentEvent::TurnEnd { .. } => {}
            AgentEvent::RunEnd { reason, turns, .. } => {
                self.busy = false;
                self.activity = format!("{reason} after {turns} turn(s)");
                if reason != "done" {
                    self.note(format!("run ended: {reason}"));
                }
            }
            AgentEvent::LimitReached {
                turns,
                max_turns,
                message,
                hint,
            } => {
                self.busy = false;
                self.note(format!("{message} ({turns}/{max_turns}); {hint}"));
            }
            AgentEvent::AgentEnd => {
                self.busy = false;
            }
            AgentEvent::Error { message } => {
                self.busy = false;
                self.note(format!("error: {message}"));
            }
        }
    }

    fn on_update(&mut self, update: MessageUpdate) {
        match update {
            MessageUpdate::Delta { text } => {
                if self.assistant_index.is_none() {
                    self.start_assistant();
                }
                self.assistant_text.push_str(&text);
                let snapshot = self.assistant_text.clone();
                self.set_assistant_text(&snapshot);
                self.scroll.scroll_to_bottom();
            }
            MessageUpdate::ThinkingDelta { .. } => {}
            MessageUpdate::ToolCallStart { id, name } => {
                if !self.tool_indices.contains_key(&id) {
                    let block =
                        TruncatedBlock::new(self.theme, Text::from(name.clone())).max_lines(6);
                    self.messages.push_block(ContentBlock::ToolCall {
                        name: name.clone(),
                        content: block,
                    });
                    let index = self.messages.len().saturating_sub(1);
                    self.tool_indices.insert(id.clone(), index);
                    self.tool_args.insert(id, String::new());
                }
                self.activity = format!("calling {name}");
            }
            MessageUpdate::ToolCallDelta { id, chunk, .. } => {
                self.tool_args
                    .entry(id.clone())
                    .or_default()
                    .push_str(&chunk);
                if let Some(index) = self.tool_indices.get(&id).copied()
                    && let Some(ContentBlock::ToolCall { content, .. }) =
                        self.messages.block_mut(index)
                {
                    content.set_content(Text::from(
                        self.tool_args.get(&id).cloned().unwrap_or_default(),
                    ));
                }
            }
            MessageUpdate::ToolCallEnd { .. } => {}
            MessageUpdate::Usage { usage } => {
                self.usage = usage.output;
            }
            MessageUpdate::StopReason { .. } | MessageUpdate::Unknown { .. } => {}
        }
    }

    fn start_assistant(&mut self) {
        if self.assistant_index.is_some() {
            return;
        }
        self.assistant_text.clear();
        self.messages
            .push(UiMessage::plain(Role::Assistant, String::new()));
        self.assistant_index = Some(self.messages.len().saturating_sub(1));
    }

    fn set_assistant_text(&mut self, text: &str) {
        if self.assistant_index.is_none() {
            self.start_assistant();
        }
        if let Some(index) = self.assistant_index
            && let Some(ContentBlock::Message { content, .. }) = self.messages.block_mut(index)
        {
            *content = markdown_text(text, self.theme);
        }
    }
}

/// The slash commands implemented by this binary.
///
/// Scheme commands are merged on top of these, so a Scheme registration can
/// replace a built-in summary or add a new command.
fn builtin_commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("help", "Show commands and key help"),
        CommandSpec::new("quit", "Exit intron").with_alias("q"),
        CommandSpec::new("clear", "Clear the transcript"),
        CommandSpec::new("model", "Choose a model, or /model NAME"),
        CommandSpec::new("provider", "Switch provider: /provider NAME"),
        CommandSpec::new("abort", "Abort the running turn"),
        CommandSpec::new("tools", "List registered tools"),
        CommandSpec::new("skills", "List available skills"),
        CommandSpec::new("session", "Show the current session"),
        CommandSpec::new("recap", "Summarise the session so far"),
    ]
}

fn scheme_commands(worker: &Worker) -> Vec<CommandSpec> {
    worker
        .scheme()
        .host
        .commands
        .read()
        .map(|commands| {
            commands
                .iter()
                .map(|entry| CommandSpec::new(entry.name.clone(), entry.summary.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// Merge Scheme commands into the built-in catalog by canonical name.
fn merge_commands(mut builtins: Vec<CommandSpec>, scheme: Vec<CommandSpec>) -> Vec<CommandSpec> {
    for spec in scheme {
        if let Some(existing) = builtins.iter_mut().find(|entry| entry.name == spec.name) {
            existing.summary = spec.summary;
            existing.aliases.extend(spec.aliases);
            if spec.group.is_some() {
                existing.group = spec.group;
            }
        } else {
            builtins.push(spec);
        }
    }
    builtins
}

/// Handle a key while the command palette is visible.
///
/// Navigation keys are consumed by the popup. Tab and Enter accept the
/// selected command into `input` without submitting it, and Esc dismisses the
/// palette while keeping the input. Everything else returns `false` so typing
/// and editing still reach the text field.
fn handle_command_popup_input(input: &mut TextField, popup: &mut CommandPopup, key: Input) -> bool {
    if !popup.is_visible() {
        return false;
    }
    match key {
        Input::Up | Input::Down | Input::PageUp | Input::PageDown | Input::Home | Input::End => {
            popup.handle_input(key);
            true
        }
        Input::Tab | Input::Enter => {
            if matches!(popup.handle_input(key), PopupAction::Accept(_)) {
                if let Some(completion) = popup.completion() {
                    apply_command_completion(input, popup, completion);
                }
                true
            } else {
                false
            }
        }
        Input::Esc => {
            popup.handle_input(key);
            true
        }
        _ => false,
    }
}

fn apply_command_completion(
    input: &mut TextField,
    popup: &mut CommandPopup,
    completion: CommandCompletion,
) {
    match completion {
        CommandCompletion::Insert(text) => {
            let cursor = Position::new(0, text.chars().count());
            input.set_content(&text, cursor);
            popup.sync_from_input(&text);
        }
    }
}

/// Build the model selector, marking the current model with the popup's own
/// current-item marker.
fn model_picker(theme: Theme, models: Vec<ModelChoice>) -> Popup<PopupEntry> {
    let current = models.iter().position(|model| model.current);
    let entries = models
        .into_iter()
        .map(|model| PopupEntry::new(model.id))
        .collect();
    let mut picker = Popup::new(theme, entries);
    picker.set_placement(PopupPlacement::Above);
    picker.set_max_rows(8);
    picker.set_current(current);
    picker.open();
    picker
}

/// The model id the picker would hand to `Worker::select_model`.
fn model_selection_target(picker: &Popup<PopupEntry>) -> Option<String> {
    picker.selected_item().map(|entry| entry.label.clone())
}

fn tool_text(name: &str, result: &ToolResult, duration_ms: u64) -> String {
    let status = if result.is_error { "failed" } else { "done" };
    let mut text = format!("{name} · {status} · {duration_ms} ms\n{}", result.content);
    if let Some(details) = &result.details {
        text.push_str(&format!("\n{}", compact_json(details)));
    }
    text
}

fn compact_json(value: &serde_json::Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 160 {
        let shortened: String = text.chars().take(160).collect();
        format!("{shortened}…")
    } else {
        text
    }
}

fn shorten_home(path: &str) -> String {
    if let Some(home) = std::env::var_os("HOME") {
        let home = home.to_string_lossy();
        if let Some(rest) = path.strip_prefix(home.as_ref()) {
            return format!("~{rest}");
        }
    }
    path.to_string()
}

/// Run the terminal interface until the user quits.
pub async fn run(worker: Worker) -> std::io::Result<()> {
    App::new(worker).run().await
}

fn display_width(text: &str) -> usize {
    use unicode_width::UnicodeWidthStr;
    text.width()
}

fn truncate_width(text: &str, max: usize) -> String {
    if display_width(text) <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut width = 0;
    for ch in text.chars() {
        let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width + 1 > max {
            break;
        }
        out.push(ch);
        width += ch_width;
    }
    out.push('…');
    out
}

impl App {
    async fn refresh_scheme(&mut self) {
        let scheme = self.worker.scheme();
        self.scheme_status = scheme.status_segments().await;
        self.scheme_panes = scheme.pane_lines().await;
        self.sync_command_catalog();
    }

    fn pane_height(&self) -> u16 {
        let lines: usize = self
            .scheme_panes
            .iter()
            .map(|(_, lines)| lines.len().saturating_add(1))
            .sum();
        lines.min(6) as u16
    }

    fn render_panes(&self, area: Rect, buf: &mut Buffer) {
        let mut y = area.y;
        for (name, lines) in &self.scheme_panes {
            if y >= area.y + area.height {
                break;
            }
            let header = Line::from(Span::styled(
                format!(" {name}"),
                Style::default()
                    .fg(self.theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
            Paragraph::new(header)
                .style(Style::default().bg(self.theme.bg))
                .render(
                    Rect {
                        y,
                        height: 1,
                        ..area
                    },
                    buf,
                );
            y += 1;
            for line in lines {
                if y >= area.y + area.height {
                    break;
                }
                Paragraph::new(Line::from(Span::styled(
                    format!(" {line}"),
                    Style::default().fg(self.theme.text_muted),
                )))
                .style(Style::default().bg(self.theme.bg))
                .render(
                    Rect {
                        y,
                        height: 1,
                        ..area
                    },
                    buf,
                );
                y += 1;
            }
        }
    }

    fn status_left(&self, row: u8) -> String {
        self.scheme_status
            .iter()
            .filter(|(segment_row, side, _)| *segment_row == row && side == "left")
            .map(|(_, _, text)| text.as_str())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn status_right(&self, row: u8) -> String {
        self.scheme_status
            .iter()
            .filter(|(segment_row, side, _)| *segment_row == row && side == "right")
            .map(|(_, _, text)| text.as_str())
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn key_name(key: crossterm::event::KeyEvent) -> Option<String> {
    use crossterm::event::KeyCode;
    let name = match key.code {
        KeyCode::Char(ch) if key.modifiers.contains(KeyModifiers::CONTROL) => {
            format!("C-{}", ch.to_ascii_lowercase())
        }
        KeyCode::Char(ch) if key.modifiers.contains(KeyModifiers::ALT) => {
            format!("M-{}", ch.to_ascii_lowercase())
        }
        KeyCode::Char(ch) => ch.to_string(),
        KeyCode::Enter => "<enter>".to_string(),
        KeyCode::Esc => "<esc>".to_string(),
        KeyCode::Tab => "<tab>".to_string(),
        KeyCode::Backspace => "<backspace>".to_string(),
        KeyCode::Up => "<up>".to_string(),
        KeyCode::Down => "<down>".to_string(),
        KeyCode::Left => "<left>".to_string(),
        KeyCode::Right => "<right>".to_string(),
        KeyCode::PageUp => "<pageup>".to_string(),
        KeyCode::PageDown => "<pagedown>".to_string(),
        _ => return None,
    };
    Some(name)
}

/// A deliberately small markdown view for assistant prose: fenced code gets a
/// panel colour, headings are bold primary, inline code is green and emphasis
/// markers are removed. The full promptui-markdown widget can replace this
/// once the transcript owns a real block renderer.
fn markdown_text(text: &str, theme: Theme) -> Text<'static> {
    let mut lines = Vec::new();
    let mut in_code = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            lines.push(Line::from(Span::styled(
                line.to_string(),
                Style::default().fg(theme.success).bg(theme.element_bg),
            )));
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("### ") {
            lines.push(Line::from(Span::styled(
                heading.to_string(),
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            )));
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("## ") {
            lines.push(Line::from(Span::styled(
                heading.to_string(),
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            )));
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("# ") {
            lines.push(Line::from(Span::styled(
                heading.to_string(),
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            )));
            continue;
        }
        let mut spans = Vec::new();
        for (index, part) in line.split('`').enumerate() {
            if part.is_empty() {
                continue;
            }
            if index % 2 == 1 {
                spans.push(Span::styled(
                    part.to_string(),
                    Style::default().fg(theme.success),
                ));
            } else {
                spans.push(Span::styled(
                    part.replace("**", "").replace("__", ""),
                    Style::default().fg(theme.text),
                ));
            }
        }
        lines.push(Line::from(spans));
    }
    Text::from(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed_input(text: &str) -> TextField {
        let mut input = TextField::new(Theme::default());
        let cursor = Position::new(0, text.chars().count());
        input.set_content(text, cursor);
        input
    }

    fn command_popup() -> CommandPopup {
        CommandPopup::new(
            Theme::default(),
            vec![
                CommandSpec::new("model", "Choose a model"),
                CommandSpec::new("mode", "Set modes"),
                CommandSpec::new("help", "Show help"),
            ],
        )
    }

    #[test]
    fn catalog_contains_builtins_and_scheme_commands() {
        let merged = merge_commands(
            builtin_commands(),
            vec![CommandSpec::new("deploy", "Ship the current branch")],
        );
        let names: Vec<&str> = merged.iter().map(|command| command.name.as_str()).collect();
        for expected in [
            "help", "quit", "clear", "model", "provider", "abort", "tools", "skills", "session",
            "recap", "deploy",
        ] {
            assert!(
                names.contains(&expected),
                "catalog is missing {expected}: {names:?}"
            );
        }
    }

    #[test]
    fn scheme_commands_replace_builtin_summaries_without_duplicating() {
        let merged = merge_commands(
            builtin_commands(),
            vec![CommandSpec::new("model", "Scheme model picker")],
        );
        let models: Vec<&CommandSpec> = merged
            .iter()
            .filter(|command| command.name == "model")
            .collect();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].summary, "Scheme model picker");
    }

    #[test]
    fn tab_acceptance_inserts_the_command_once_and_closes_the_popup() {
        let mut input = typed_input("/mo");
        let mut popup = command_popup();
        assert!(popup.sync_from_input(&input.content()));

        assert!(handle_command_popup_input(
            &mut input,
            &mut popup,
            Input::Tab
        ));
        assert_eq!(input.content(), "/model ");
        assert_eq!(input.content().matches('/').count(), 1);
        assert!(!popup.is_visible());
    }

    #[test]
    fn enter_acceptance_does_not_submit_and_the_next_enter_does() {
        let mut input = typed_input("/mo");
        let mut popup = command_popup();
        assert!(popup.sync_from_input(&input.content()));

        assert!(handle_command_popup_input(
            &mut input,
            &mut popup,
            Input::Enter
        ));
        assert_eq!(input.content(), "/model ");
        assert!(!popup.is_visible());

        assert_eq!(
            input.input(Input::Enter),
            TextFieldAction::Submit("/model ".to_string())
        );
    }

    #[test]
    fn navigation_keys_are_consumed_by_the_popup() {
        let mut input = typed_input("/");
        let mut popup = command_popup();
        assert!(popup.sync_from_input(&input.content()));
        let before = popup.popup().selected_index();

        assert!(handle_command_popup_input(
            &mut input,
            &mut popup,
            Input::Down
        ));
        assert_ne!(popup.popup().selected_index(), before);
        assert_eq!(input.content(), "/");

        assert!(handle_command_popup_input(
            &mut input,
            &mut popup,
            Input::Esc
        ));
        assert!(!popup.is_visible());
        assert_eq!(input.content(), "/");
    }

    #[test]
    fn model_picker_marks_current_and_selects_the_navigated_id() {
        let models = vec![
            ModelChoice {
                id: "mock/alpha".to_string(),
                current: true,
            },
            ModelChoice {
                id: "mock/beta".to_string(),
                current: false,
            },
            ModelChoice {
                id: "mock/gamma".to_string(),
                current: false,
            },
        ];
        let mut picker = model_picker(Theme::default(), models);
        assert!(picker.is_open());
        assert_eq!(picker.current(), Some(0));
        assert_eq!(
            model_selection_target(&picker),
            Some("mock/alpha".to_string())
        );

        assert_eq!(picker.handle_input(Input::Down), PopupAction::None);
        assert_eq!(
            model_selection_target(&picker),
            Some("mock/beta".to_string())
        );
        assert_eq!(picker.handle_input(Input::Enter), PopupAction::Accept(1));
        assert_eq!(
            model_selection_target(&picker),
            Some("mock/beta".to_string())
        );
    }
}
