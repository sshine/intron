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
use intron_core::tool::ToolResult;
use intron_server::Worker;
use promptui_core::input::Input;
use promptui_core::theme::Theme;
use promptui_core::widgets::message_list::{ContentBlock, Message as UiMessage, MessageList, Role};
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
    repl_tx: mpsc::UnboundedSender<String>,
    repl_rx: mpsc::UnboundedReceiver<String>,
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
            repl_tx,
            repl_rx,
        }
    }

    pub async fn run(mut self) -> io::Result<()> {
        let mut terminal = ratatui::init();
        let _ = execute!(io::stdout(), EnableMouseCapture);
        let mut events = crossterm::event::EventStream::new();
        let mut ticker = interval(Duration::from_millis(66));
        let result = loop {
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
            let chunks = Layout::vertical([
                Constraint::Min(3),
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
            self.render_status(chunks[1], frame.buffer_mut());
            (&self.input).render(chunks[2], frame.buffer_mut());
            if let Some(position) = self.input.cursor_position(chunks[2]) {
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
        let right_text = format!("{} ", self.model);
        let right_width = display_width(&right_text);
        let mut left_text = format!(" {path}  ·  {}", self.session_id);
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
            format!("· {}", self.activity)
        };
        let right2_text = "intron ";
        let right2_width = display_width(right2_text);
        let mut left2_text = format!(" {activity}  ·  {} tokens", self.usage);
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
        match name {
            "quit" | "q" => self.should_quit = true,
            "help" => self.note(
                "/help /quit /clear /model NAME /abort /tools /skills /session /recap\n\
                 ,expr evaluates Scheme in the worker; ,@expr targets the worker explicitly",
            ),
            "clear" => {
                self.messages = MessageList::new(self.theme);
                self.assistant_index = None;
            }
            "model" if !rest.is_empty() => {
                self.worker.set_model(rest.to_string());
                self.model = rest.to_string();
                self.note(format!("model = {rest}"));
            }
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
            *content = Text::from(text.to_string());
        }
    }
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
