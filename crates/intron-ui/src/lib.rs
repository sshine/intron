//! The promptui terminal interface.

mod activity;
mod agent;
mod clipboard;
mod code_panel;
mod history_block;
mod image_preview;
mod labels;
mod log;
mod markdown;
mod mascot;
mod scroll;
mod shell_block;
mod splash;
mod statusline;
mod subagent_panel;
mod syntax;
mod theme;
mod transcript;

pub use log::{LogWriter, TuiLog};

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, MouseButton,
    MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use futures::{FutureExt, StreamExt};
use ratatui::backend::Backend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Margin, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap};
use tokio::sync::{broadcast, mpsc};
use tokio::time::{MissedTickBehavior, interval};

use activity::ActivityHit;
use agent::AgentCatalog;
use clipboard::ClipboardImage;
use image_preview::{ImageGallery, ImageOutcome, MAX_IMAGE_COLS, MAX_PREVIEW_ROWS, save_rgba_png};
use intron_core::event::{AgentEvent, MessageUpdate};
use intron_core::palette::Palette;
use intron_core::plugin::{ComposerAction, ComposerSnapshot, SpinnerSpec};
use intron_core::selection::{ModelChoice, best_model_match, model_match_score};
use intron_core::session::{History, Visibility};
use intron_core::subagent::SubagentState;
use intron_core::table::TableBorderStyle;
use intron_core::tool::ToolResult;
use intron_scheme::registry::StatusSegment;
use intron_server::{SessionView, Worker};
use labels::{model_label, provider_label};
use markdown::{MarkdownImagePlacement, TableStyle, markdown_text, markdown_text_with_images};
use promptui_core::input::Input;
use promptui_core::selection::Position;
use promptui_core::text_input::{ClipboardSink, InputOutcome, TextInputState};
use promptui_core::theme::Theme;
use promptui_core::widgets::command_popup::{CommandCompletion, CommandPopup, CommandSpec};
use promptui_core::widgets::message_list::{ContentBlock, Message as UiMessage, MessageList, Role};
use promptui_core::widgets::popup::{Popup, PopupAction, PopupEntry, PopupPlacement};
use promptui_core::widgets::scroll_box::ScrollBox;
use promptui_core::widgets::text_field::TextField;
use promptui_core::widgets::turn_activity::{
    ActivityItem, ActivityKind, ActivityStatus, TurnActivity,
};
use scroll::{ScrollAccumulator, WheelDirection};
use shell_block::ShellBlock;
use statusline::{
    STATUS_SEPARATOR, StatusItem, StatusRegion, StatusSide, below_status, builtin_below_items,
    builtin_composer_items, centered_x, fit_composer_statusline, merge_status_items, spinner_width,
};
use subagent_panel::{SubagentPanel, clamp_panel_height};
use transcript::{
    CellPos, Selection, SelectionMask, SelectionState, Transcript, TranscriptSnapshot,
};

/// Why a model list was requested. The cache is warmed at boot; the full
/// picker only opens when the user asks for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelRequest {
    Cache,
    Picker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArgumentKind {
    Models,
    Efforts,
}

/// The two screens the app can be on. The splash is the home scene; the chat
/// scene is the normal transcript. This is a layout decision, not a transcript
/// decoration: while the splash is showing, the transcript and plugin panes
/// are not drawn at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scene {
    Splash,
    Chat,
}

/// Compact lifecycle notes for background children. A replayed event for the
/// same child and state must not add a second transcript line.
#[derive(Default)]
struct SubagentNotes {
    states: HashMap<String, String>,
}

impl SubagentNotes {
    fn note(&mut self, session_id: &str, description: &str, state: &str) -> Option<String> {
        if self.states.get(session_id).map(String::as_str) == Some(state) {
            return None;
        }
        self.states
            .insert(session_id.to_string(), state.to_string());
        let verb = match state {
            "started" => "started",
            "completed" => "completed",
            "cancelled" => "cancelled",
            _ => "failed",
        };
        Some(format!("subagent {verb}: {description}"))
    }
}

/// The `/model` argument completion. `key` identifies the parsed tokens so a
/// sync with the same query keeps the highlighted row, while new input resets
/// the selection to the best match.
struct ArgumentCompletion {
    popup: Popup<PopupEntry>,
    kind: ArgumentKind,
    key: String,
    /// The resolved model in `Efforts` mode.
    model: Option<String>,
}

/// The app-owned view of one session, saved across a real session handoff.
/// The `Worker` owns the session and its agent; this struct only preserves what
/// the TUI has drawn so returning to the parent is not a lossy reload.
struct SavedSessionView {
    session_id: String,
    messages: MessageList,
    scroll: ScrollBox,
    activities: HashMap<usize, TurnActivity>,
    markdown_masks: HashMap<usize, SelectionMask>,
    markdown_images: HashMap<usize, Vec<MarkdownImagePlacement>>,
    shell_blocks: HashMap<usize, ShellBlock>,
    assistant_index: Option<usize>,
    assistant_text: String,
    assistant_width: u16,
    current_activity: Option<usize>,
    thought_block: Option<usize>,
    turn_prose: bool,
    thought_text: String,
    thought_started: Option<Instant>,
    tool_items: HashMap<String, (usize, usize)>,
    history_blocks: HashMap<usize, History>,
    replayed_assistants: Vec<(usize, String)>,
    history_seen: HashSet<String>,
    context_tokens: u64,
    activity: String,
    input_text: String,
    input_cursor: Position,
}

/// The enlarged preview opened by clicking an inline image.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImageViewer {
    path: PathBuf,
    alt: String,
}

/// What the draw pass has ready for the viewer overlay.
struct PreparedViewer {
    alt: String,
    render: Result<image_preview::ImageRender, String>,
}

pub struct App {
    worker: Worker,
    theme: Theme,
    /// The four base colours `theme` was built from, used to notice a live
    /// `,set colorOrange` (or any other base colour) from the sampler.
    palette: Palette,
    messages: MessageList,
    /// Whether the home splash or the transcript owns the space above the
    /// composer. A fresh session starts on the splash; anything that writes a
    /// message moves to the chat scene.
    scene: Scene,
    /// When the current splash scene began, for the mascot's blink. It is reset
    /// whenever the splash is (re)entered, never while it stays on screen.
    splash_started: Instant,
    /// Whether the mascot's eyes are currently closed. The UI redraws on the
    /// transition, not on every tick.
    mascot_blink: bool,
    scroll: ScrollBox,
    /// Wheel notches gathered during one loop iteration. A burst is applied
    /// once, not once per SGR event.
    scroll_accumulator: ScrollAccumulator,
    input: TextField,
    spinner_spec: SpinnerSpec,
    spinner_started: std::time::Instant,
    events: broadcast::Receiver<AgentEvent>,
    busy: bool,
    /// A `!` line is running through the bash tool. Kept apart from `busy` so
    /// ^C can abort it without pretending the model is thinking.
    shell_running: bool,
    /// The composer is in shell mode: the invisible `!` has been pressed and
    /// the buffer is a command, not a prompt.
    shell_mode: bool,
    should_quit: bool,
    activity: String,
    model: String,
    /// The effective reasoning effort for `model`, when it advertises levels.
    effort: Option<String>,
    /// The display-only agent catalog and its active label. A later subagent
    /// session can replace this with the session's own agent id.
    agent: AgentCatalog,
    /// The agent label the statusline shows. It can be a child's own agent
    /// (`general`), which is not necessarily in the root picker's catalog.
    active_agent: String,
    session_id: String,
    cwd: String,
    context_tokens: u64,
    context_window: Option<u64>,
    assistant_index: Option<usize>,
    assistant_text: String,
    /// The content width the assistant block was last laid out for. A resize
    /// re-renders the prose so tables fit the new width.
    assistant_width: u16,
    table_style: TableStyle,
    /// A `TurnActivity` stored beside a placeholder block in the message list.
    /// The placeholder keeps activity and prose in one ordered sequence.
    activities: RefCell<HashMap<usize, TurnActivity>>,
    /// Markdown table and code-panel chrome, keyed by assistant block. Stored
    /// beside the rendered `Text` because a `ContentBlock` carries no mask.
    markdown_masks: RefCell<HashMap<usize, SelectionMask>>,
    /// Inline image previews inside Markdown blocks, keyed by block. Used to
    /// turn a mouse click on a preview into the enlarged viewer's file path.
    markdown_images: RefCell<HashMap<usize, Vec<MarkdownImagePlacement>>>,
    /// Decoded previews and queued Kitty graphics escape sequences. Markdown
    /// layout adds a preview here and the draw path flushes its transmission
    /// before painting the placeholder cells.
    images: RefCell<ImageGallery>,
    /// The enlarged preview overlay, if the user clicked an inline image.
    image_viewer: Option<ImageViewer>,
    /// Where each activity was last drawn, for click handling.
    activity_areas: RefCell<HashMap<usize, activity::ActivityArea>>,
    /// Compact `!` output panels, stored beside placeholder blocks in the
    /// message list. A shell command deliberately does not create a
    /// `TurnActivity`.
    shell_blocks: RefCell<HashMap<usize, ShellBlock>>,
    /// Persisted plugin notes, stored beside placeholder blocks in the message
    /// list so they scroll with the transcript.
    history_blocks: RefCell<HashMap<usize, History>>,
    /// Assistant messages replayed from the session, keyed by block. Their
    /// Markdown is laid out on the first draw, when the content width is
    /// known, and re-laid out on a resize like a streaming reply.
    replayed_assistants: Vec<(usize, String)>,
    /// History entry ids already shown. Replay and the live event can both
    /// deliver the same note; this makes that one block, not two. `/clear`
    /// deliberately keeps the set so a stale event cannot resurrect a cleared
    /// note.
    history_seen: HashSet<String>,
    /// The activity block for the current phase (prose segment). It survives
    /// tool-only turns so a long tool loop reads as one summary.
    current_activity: Option<usize>,
    /// The activity block that will receive the current reasoning item. It is
    /// reserved when the thought starts, before any answer prose, so a
    /// reasoning-then-answer turn keeps the thought above the answer.
    thought_block: Option<usize>,
    /// Whether the current turn has produced assistant prose. New prose closes
    /// the previous phase's activity.
    turn_prose: bool,
    thought_text: String,
    /// When the current thought started streaming, for its duration.
    thought_started: Option<std::time::Instant>,
    /// tool call id -> (activity block, item index).
    tool_items: HashMap<String, (usize, usize)>,
    scheme_status: Vec<StatusSegment>,
    scheme_panes: Vec<(String, Vec<String>)>,
    footer_lines: Vec<String>,
    composer_lines: Vec<String>,
    pending_title: Option<String>,
    /// Assistant prose accumulated from stream deltas. Rebuilding the rendered
    /// `Text` on every token makes a long reply quadratic, so the block is only
    /// rebuilt once per drawn frame.
    assistant_dirty: bool,
    repl_tx: mpsc::UnboundedSender<String>,
    repl_rx: mpsc::UnboundedReceiver<String>,
    scheme_done_tx: mpsc::UnboundedSender<()>,
    scheme_done_rx: mpsc::UnboundedReceiver<()>,
    shell_tx: mpsc::UnboundedSender<ShellOutcome>,
    shell_rx: mpsc::UnboundedReceiver<ShellOutcome>,
    command_popup: CommandPopup,
    scheme_generation: u64,
    model_picker: Option<Popup<PopupEntry>>,
    agent_picker: Option<Popup<PopupEntry>>,
    model_tx: mpsc::UnboundedSender<Result<Vec<ModelChoice>, String>>,
    model_rx: mpsc::UnboundedReceiver<Result<Vec<ModelChoice>, String>>,
    /// The last fetched model choices, so `/model` argument completion renders
    /// immediately after the first fetch and can resolve a fuzzy query.
    model_choices: Vec<ModelChoice>,
    models_loading: bool,
    /// A fetch was started for `/model` with no arguments (the full picker),
    /// not merely to warm the argument cache.
    model_picker_pending: bool,
    /// A model command that arrived before the model list did.
    pending_model_apply: Option<(String, Option<String>)>,
    /// `/model <query>` and `/model <model> <effort>` completion.
    argument_completion: Option<ArgumentCompletion>,
    /// The composer text that Esc dismissed, so a per-key sync does not reopen
    /// the same completion until the text changes.
    argument_dismissed: Option<String>,
    /// `/effort` with no arguments lists the current model's levels.
    effort_picker: Option<Popup<PopupEntry>>,
    /// `/effort` asked for the picker before the model cache was ready.
    effort_picker_pending: bool,
    input_state: TextInputState,
    input_area: Rect,
    quit_modal: bool,
    clear_screen: bool,
    clipboard: Arc<dyn clipboard::ClipboardBackend>,
    clipboard_tx: mpsc::UnboundedSender<Option<String>>,
    clipboard_rx: mpsc::UnboundedReceiver<Option<String>>,
    clipboard_image_tx: mpsc::UnboundedSender<Option<ClipboardImage>>,
    clipboard_image_rx: mpsc::UnboundedReceiver<Option<ClipboardImage>>,
    /// Outstanding clipboard writes. A yank waits for them so a ^U that was
    /// just issued is visible in the system clipboard before it is read back.
    clipboard_pending: Arc<(Mutex<usize>, Condvar)>,
    /// The transcript as last painted. Mouse cells map onto this snapshot, so
    /// a copy returns the visible text rather than a Markdown reconstruction.
    transcript_snapshot: RefCell<TranscriptSnapshot>,
    /// Drag-to-select state. Scrolling cancels it, so a highlight never lies
    /// about the text that a release would copy.
    selection: SelectionState,
    /// The previous left click, for double- and triple-click detection.
    last_click: Option<(Instant, CellPos, u8)>,
    /// Where the current left button press landed, so an image opens only on
    /// a matching press/release and not on a stray release event.
    image_click_press: Option<(u16, u16)>,
    /// A transient status-row confirmation such as `Copied 42 chars`.
    flash: Option<(String, Instant)>,
    /// The last lifecycle state noted per background child.
    subagent_notes: SubagentNotes,
    /// The overview list, filter, preview and selection.
    subagent_panel: SubagentPanel,
    /// Parent and child views the user has left. Alt+Left and `/parent` pop
    /// one entry; the worker's session is the one actually rendered.
    session_stack: Vec<SavedSessionView>,
}

impl App {
    pub fn new(worker: Worker) -> Self {
        // The terminal background shows through everything except the surfaces
        // that should read as a panel. This is the OpenCode look. The four
        // accents come from the settings file the worker already loaded, so a
        // palette saved on an earlier run is visible from the first frame.
        let palette = worker
            .scheme()
            .host
            .settings
            .read()
            .map(|settings| settings.palette())
            .unwrap_or_default();
        let theme = theme::theme_from_palette(palette);
        let mut input = TextField::new(theme);
        // One cell of horizontal padding keeps the text off the left rail; the
        // statusline supplies the only interior row below the text, so vertical
        // padding stays at zero and the panel does not double-space itself.
        input.set_padding(promptui_core::widgets::padding::Padding::symmetric(1, 0));
        input.set_min_height(1);
        input.set_max_height(8);
        let session_id = worker.session_id();
        let model = worker.model();
        let effort = worker.effort();
        let agent = AgentCatalog::new(worker.agents(), Some(&worker.agent()));
        let active_agent = worker.agent();
        let state = worker.state_json();
        let cwd = state
            .get("cwd")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        let (repl_tx, repl_rx) = mpsc::unbounded_channel();
        let (scheme_done_tx, scheme_done_rx) = mpsc::unbounded_channel();
        let (shell_tx, shell_rx) = mpsc::unbounded_channel();
        let (model_tx, model_rx) = mpsc::unbounded_channel();
        let (clipboard_tx, clipboard_rx) = mpsc::unbounded_channel();
        let (clipboard_image_tx, clipboard_image_rx) = mpsc::unbounded_channel();
        let scheme_generation = worker.scheme().host.generation();
        let command_popup = CommandPopup::new(
            theme,
            merge_commands(builtin_commands(), scheme_commands(&worker)),
        );
        let messages = MessageList::new(theme);
        let mut app = Self {
            events: worker.subscribe(),
            worker,
            theme,
            palette,
            messages,
            scene: Scene::Splash,
            splash_started: std::time::Instant::now(),
            mascot_blink: false,
            scroll: ScrollBox::new(),
            scroll_accumulator: ScrollAccumulator::new(),
            input,
            spinner_spec: SpinnerSpec::default(),
            spinner_started: std::time::Instant::now(),
            busy: false,
            shell_running: false,
            shell_mode: false,
            should_quit: false,
            activity: "ready".to_string(),
            model,
            effort,
            agent,
            active_agent,
            session_id,
            cwd,
            context_tokens: 0,
            context_window: None,
            assistant_index: None,
            assistant_text: String::new(),
            assistant_width: 0,
            table_style: TableStyle::default(),
            activities: RefCell::new(HashMap::new()),
            markdown_masks: RefCell::new(HashMap::new()),
            markdown_images: RefCell::new(HashMap::new()),
            images: RefCell::new(ImageGallery::new()),
            image_viewer: None,
            activity_areas: RefCell::new(HashMap::new()),
            shell_blocks: RefCell::new(HashMap::new()),
            history_blocks: RefCell::new(HashMap::new()),
            history_seen: HashSet::new(),
            replayed_assistants: Vec::new(),
            current_activity: None,
            thought_block: None,
            turn_prose: false,
            thought_text: String::new(),
            thought_started: None,
            tool_items: HashMap::new(),
            scheme_status: Vec::new(),
            scheme_panes: Vec::new(),
            footer_lines: Vec::new(),
            composer_lines: Vec::new(),
            pending_title: None,
            assistant_dirty: false,
            repl_tx,
            repl_rx,
            scheme_done_tx,
            scheme_done_rx,
            shell_tx,
            shell_rx,
            command_popup,
            scheme_generation,
            model_picker: None,
            agent_picker: None,
            model_tx,
            model_rx,
            model_choices: Vec::new(),
            models_loading: false,
            model_picker_pending: false,
            pending_model_apply: None,
            argument_completion: None,
            argument_dismissed: None,
            effort_picker: None,
            effort_picker_pending: false,
            input_state: TextInputState::default(),
            input_area: Rect::default(),
            quit_modal: false,
            clear_screen: false,
            clipboard: Arc::new(clipboard::SystemClipboard::default()),
            clipboard_tx,
            clipboard_rx,
            clipboard_image_tx,
            clipboard_image_rx,
            clipboard_pending: Arc::new((Mutex::new(0), Condvar::new())),
            transcript_snapshot: RefCell::new(TranscriptSnapshot::default()),
            selection: SelectionState::default(),
            last_click: None,
            image_click_press: None,
            flash: None,
            subagent_notes: SubagentNotes::default(),
            subagent_panel: SubagentPanel::default(),
            session_stack: Vec::new(),
        };
        // A resumed session replays its messages and persisted notes in path
        // order before the first frame. `history_seen` absorbs a live event for
        // the same note if the background event loop races this snapshot.
        app.replay_session();
        // Warm the model cache so `/model hai` can rank as soon as the first
        // key arrives. This never blocks the first frame.
        app.request_models(ModelRequest::Cache);
        app
    }

    /// Replay the current session path into the transcript. Messages and
    /// history notes keep their relative order; `run_end` and `recap` entries
    /// are bookkeeping and are skipped, as are tool calls and reasoning (the
    /// transcript replays prose, not the activity summary).
    ///
    /// This is deliberately small and reuses `Worker::session_entries`, so a
    /// full session switch elsewhere can call the same replay helper.
    fn replay_session(&mut self) {
        // Force the first draw to lay out replayed replies even when a later
        // session switch reuses an App whose width is already known.
        self.assistant_width = 0;
        for entry in self.worker.session_entries() {
            if entry.kind == "history" {
                if let Some(history) = entry.history {
                    self.push_history(&entry.id, history);
                }
                continue;
            }
            if entry.kind != "message" {
                continue;
            }
            let Some(message) = entry.message else {
                continue;
            };
            match message.role {
                intron_core::message::Role::User => {
                    let text = display_text(&message.text()).into_owned();
                    if !text.is_empty() {
                        self.messages.push(UiMessage::plain(Role::User, text));
                    }
                }
                intron_core::message::Role::Assistant => {
                    let text = message.answer_text();
                    if text.is_empty() {
                        continue;
                    }
                    self.messages
                        .push(UiMessage::plain(Role::Assistant, String::new()));
                    let index = self.messages.len().saturating_sub(1);
                    self.replayed_assistants
                        .push((index, display_text(&text).into_owned()));
                }
                intron_core::message::Role::System | intron_core::message::Role::ToolResult => {}
            }
        }
        // A replayed session opens on the newest message, not the first.
        self.scroll.scroll_to_bottom();
        self.sync_scene();
    }

    /// The chat scene owns the space above the composer as soon as there is
    /// something to show. Commands that only change the model, agent or
    /// palette deliberately leave the splash in place.
    fn enter_chat(&mut self) {
        self.scene = Scene::Chat;
        self.mascot_blink = false;
    }

    /// An empty transcript is the home scene. Replay, a session switch and
    /// `/clear` all end here, so the splash is not a once-per-process cover.
    fn sync_scene(&mut self) {
        if self.messages.is_empty() {
            self.show_splash();
        } else {
            self.scene = Scene::Chat;
            self.mascot_blink = false;
        }
    }

    /// Restart the mascot's five-second blink clock when the home scene is
    /// entered, not on every frame.
    fn show_splash(&mut self) {
        self.scene = Scene::Splash;
        self.splash_started = Instant::now();
        self.mascot_blink = false;
    }

    /// Put a persisted note in transcript order. The placeholder keeps it in
    /// the message list; the side table supplies the history renderer. A
    /// harness-only or panel tag has no transcript block, so it must not leave
    /// a blank gap.
    fn push_history(&mut self, entry_id: &str, history: History) {
        if !draws_in_transcript(&history) {
            return;
        }
        if !self.history_seen.insert(entry_id.to_string()) {
            return;
        }
        self.enter_chat();
        self.messages
            .push(UiMessage::plain(Role::System, String::new()));
        let index = self.messages.len().saturating_sub(1);
        self.history_blocks.borrow_mut().insert(index, history);
        self.follow_if_following();
    }

    pub async fn run(mut self, log: Arc<TuiLog>) -> io::Result<()> {
        // The terminal is about to be taken over. From here on, stderr would
        // corrupt the frame; tracing moves into the bounded log buffer.
        log.begin_tui();
        let mut terminal = ratatui::init();
        let _ = execute!(
            io::stdout(),
            // Multi-line paste arrives as one Event::Paste, so a newline in
            // the payload does not submit the composer.
            EnableBracketedPaste,
            // The wheel scrolls the transcript. Terminals otherwise translate it
            // into arrow keys, which the composer reads as input history.
            EnableMouseCapture,
            // Distinguish Shift+Enter and Alt+Enter from plain Enter, and Esc
            // from an escape sequence. Popped again on exit.
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
        self.sync_composer_snapshot();
        let mut events = crossterm::event::EventStream::new();
        let mut ticker = interval(Duration::from_millis(66));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Status segments and panes are Scheme procedures. Calling them from
        // the draw loop would let an extension's slow procedure (or a busy
        // interpreter) stop the UI from reading the keyboard. Sample them on a
        // task of their own and apply the latest snapshot between frames.
        let mut scheme_rx = self.spawn_scheme_sampler();
        // Rendering is the expensive part of a token flood. Draw at most one
        // frame per interval, except immediately after a key so typing is
        // never queued behind a backlog of transcript work.
        let mut last_draw = std::time::Instant::now();
        let mut force_draw = true;
        let mut dirty = true;
        let result = loop {
            // Whether this iteration has anything new to show. The spinner
            // only animates while a turn is running, so an idle session does
            // not re-render a long transcript fifteen times a second.
            let mut changed = false;
            tokio::select! {
                // Input wins over a flood of agent events: the transcript may
                // fall behind, but the composer never does.
                biased;
                terminal_event = events.next() => {
                    let mut redraw_now = false;
                    let mut wheel_pending = false;
                    match terminal_event {
                        Some(Ok(event)) => match self.on_terminal_event(event) {
                            TerminalEffect::Immediate => redraw_now = true,
                            TerminalEffect::CoalescedScroll => wheel_pending = true,
                        },
                        Some(Err(error)) => break Err(error),
                        None => break Ok(()),
                    }
                    // Drain already-queued input. A fast wheel reports many SGR
                    // events in one read; folding the consecutive scrolls into
                    // one signed delta keeps each one from costing a redraw.
                    // The batch is capped so keys and agent events still get a
                    // turn, and a non-scroll event commits the scroll first so
                    // a click sees the viewport it actually pointed at.
                    let mut terminal_error = None;
                    let mut stream_closed = false;
                    for _ in 1..MAX_TERMINAL_EVENTS_PER_FRAME {
                        let queued = events.next().now_or_never();
                        let event = match queued {
                            None => break,
                            Some(None) => {
                                stream_closed = true;
                                break;
                            }
                            Some(Some(Err(error))) => {
                                terminal_error = Some(error);
                                break;
                            }
                            Some(Some(Ok(event))) => event,
                        };
                        match self.on_terminal_event(event) {
                            TerminalEffect::Immediate => {
                                self.apply_pending_scroll();
                                wheel_pending = false;
                                redraw_now = true;
                            }
                            TerminalEffect::CoalescedScroll => wheel_pending = true,
                        }
                    }
                    if wheel_pending {
                        self.apply_pending_scroll();
                        changed = true;
                    }
                    if redraw_now {
                        changed = true;
                        // Keys, paste and selection care about latency; a wheel
                        // burst is happy to wait for the next frame interval.
                        force_draw = true;
                    }
                    if let Some(error) = terminal_error {
                        break Err(error);
                    }
                    if stream_closed {
                        break Ok(());
                    }
                }
                Some(snapshot) = scheme_rx.recv() => {
                    if self.apply_scheme_snapshot(snapshot) {
                        changed = true;
                    }
                }
                Some(note) = self.repl_rx.recv() => {
                    self.note(note);
                    changed = true;
                }
                Some(outcome) = self.shell_rx.recv() => {
                    self.on_shell_done(outcome);
                    changed = true;
                }
                Some(result) = self.model_rx.recv() => {
                    self.on_models_listed(result);
                    changed = true;
                }
                Some(pasted) = self.clipboard_rx.recv() => {
                    self.apply_yank(pasted);
                    changed = true;
                }
                Some(image) = self.clipboard_image_rx.recv() => {
                    self.apply_pasted_image(image);
                    changed = true;
                }
                Some(()) = self.scheme_done_rx.recv() => {
                    // A Scheme key handler may have queued composer edits. Apply
                    // them through the same controller a physical key uses.
                    if self.apply_composer_actions() {
                        changed = true;
                    }
                }
                _ = ticker.tick() => {
                    // The spinner frame is derived from its start time, so a
                    // tick only asks for a redraw while a turn is running. A
                    // status flash needs one more frame to disappear.
                    if self.busy || self.flash.is_some() {
                        changed = true;
                    }
                    // The mascot blinks on a wall-clock cycle. Only a change
                    // in the open/closed state asks for a frame.
                    if self.scene == Scene::Splash {
                        let blink = mascot::blink(self.splash_started.elapsed());
                        if blink != self.mascot_blink {
                            self.mascot_blink = blink;
                            changed = true;
                        }
                    }
                    // An open overview shows queued -> running transitions and
                    // a ticking elapsed column. The manager snapshot is a lock
                    // over a handful of handles, not a file read.
                    if self.subagent_panel.is_open() {
                        self.refresh_subagent_rows(false);
                        changed = true;
                    }
                    if self
                        .flash
                        .as_ref()
                        .is_some_and(|(_, started)| started.elapsed() >= FLASH_DURATION)
                    {
                        self.flash = None;
                        changed = true;
                    }
                }
                event = self.events.recv() => {
                    changed = true;
                    if let Ok(event) = event {
                        self.on_agent_event(event);
                    }
                    // Drain a bounded batch. A token flood must not make the
                    // loop await one event per frame, but it also must not
                    // starve the keyboard or the spinner tick.
                    for _ in 0..MAX_EVENTS_PER_FRAME {
                        match self.events.try_recv() {
                            Ok(event) => self.on_agent_event(event),
                            Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                            Err(_) => break,
                        }
                    }
                }
            }
            // An event handler may also queue edits; drain them on every
            // wake so a plugin can change the composer without a key press.
            if self.apply_composer_actions() {
                changed = true;
            }
            if self.flush_scheme_image_previews() {
                changed = true;
            }
            if self.clear_screen {
                if let Err(error) = terminal.clear() {
                    break Err(error);
                }
                self.clear_screen = false;
                force_draw = true;
                dirty = true;
            }
            if changed {
                dirty = true;
            }
            if dirty && (force_draw || last_draw.elapsed() >= FRAME_INTERVAL) {
                if self.assistant_dirty {
                    self.flush_assistant_stream();
                }
                if let Err(error) = self.draw(&mut terminal) {
                    break Err(error);
                }
                last_draw = std::time::Instant::now();
                force_draw = false;
                dirty = false;
            }
            if self.should_quit {
                break Ok(());
            }
        };
        let _ = execute!(
            io::stdout(),
            PopKeyboardEnhancementFlags,
            DisableBracketedPaste,
            DisableMouseCapture
        );
        ratatui::restore();
        result
    }

    /// A task that samples the Scheme status row and panes on a timer. The UI
    /// only consumes snapshots; an extension that blocks in Scheme cannot
    /// block the keyboard.
    fn spawn_scheme_sampler(&self) -> mpsc::UnboundedReceiver<SchemeSnapshot> {
        let (tx, rx) = mpsc::unbounded_channel();
        let kernel = self.worker.scheme();
        let worker = self.worker.clone();
        tokio::spawn(async move {
            let mut ticker = interval(Duration::from_millis(400));
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let footer = kernel.slot_lines("footer").await;
                let composer = kernel.slot_lines("composer").await;
                // A command, key, slot or status item can call
                // `(history/append! ...)`. The event loop flushes after every
                // dispatched event; this timer catches the other Scheme entry
                // points so the note appears without waiting for a run.
                worker.flush_history();
                let (table_border, palette) = kernel
                    .host
                    .settings
                    .read()
                    .map(|settings| (settings.table_style, settings.palette()))
                    .unwrap_or_default();
                let snapshot = SchemeSnapshot {
                    context_window: worker.context_window(),
                    status: kernel.status_segments().await,
                    panes: kernel.pane_lines().await,
                    footer: footer.into_iter().flat_map(|(_, lines)| lines).collect(),
                    composer: composer.into_iter().flat_map(|(_, lines)| lines).collect(),
                    generation: kernel.host.generation(),
                    table_border,
                    palette,
                    spinner: kernel
                        .host
                        .spinner
                        .read()
                        .map(|spinner| spinner.clone())
                        .unwrap_or_default(),
                    notes: kernel.host.take_notes(),
                    title: kernel.host.take_terminal_title(),
                };
                if tx.send(snapshot).is_err() {
                    break;
                }
            }
        });
        rx
    }

    fn apply_scheme_snapshot(&mut self, snapshot: SchemeSnapshot) -> bool {
        // The sampler runs on a timer, so an unchanged snapshot must not keep
        // redrawing a long transcript while the session is idle.
        let mut changed = false;
        if self.scheme_status != snapshot.status {
            self.scheme_status = snapshot.status;
            changed = true;
        }
        if self.scheme_panes != snapshot.panes {
            self.scheme_panes = snapshot.panes;
            changed = true;
        }
        if self.footer_lines != snapshot.footer {
            self.footer_lines = snapshot.footer;
            changed = true;
        }
        if self.composer_lines != snapshot.composer {
            self.composer_lines = snapshot.composer;
            changed = true;
        }
        if self.table_style.border != snapshot.table_border {
            self.table_style.border = snapshot.table_border;
            changed = true;
            // A `,set tableStyle` applies to the block that is streaming now.
            // Blocks from earlier turns keep the style they were drawn with.
            if self.assistant_index.is_some() && !self.assistant_text.is_empty() {
                self.set_assistant_text_from_current();
            }
        }
        if self.palette != snapshot.palette {
            self.palette = snapshot.palette;
            self.theme = theme::theme_from_palette(self.palette);
            // The composer border follows the theme immediately, and the
            // command popup is cheap to rebuild with the new accents. An open
            // model picker keeps its old colours until it is reopened; its
            // selection state is more valuable than a recolour mid-list.
            self.refresh_input_color();
            let commands = self.command_popup.commands().to_vec();
            self.command_popup = CommandPopup::new(self.theme, commands);
            self.sync_command_popup();
            // A live palette change re-renders only the reply that is still
            // streaming. Earlier blocks keep the colours they were baked with,
            // because their spans are already owned by the message list.
            if self.assistant_index.is_some() && !self.assistant_text.is_empty() {
                self.set_assistant_text_from_current();
            }
            changed = true;
        }
        if self.context_window != snapshot.context_window {
            self.context_window = snapshot.context_window;
            changed = true;
        }
        if self.spinner_spec != snapshot.spinner {
            self.spinner_spec = snapshot.spinner;
            changed = true;
        }
        for note in snapshot.notes {
            self.note(note);
            changed = true;
        }
        if let Some(title) = snapshot.title {
            self.pending_title = Some(title);
            changed = true;
        }
        if snapshot.generation != self.scheme_generation {
            self.scheme_generation = snapshot.generation;
            let commands = merge_commands(builtin_commands(), scheme_commands(&self.worker));
            self.command_popup.set_commands(commands);
            self.sync_command_popup();
            // A `,set agent` or a reload can change the catalog; mirror it into
            // the display-only statusline without restarting the TUI.
            self.agent
                .refresh(self.worker.agents(), Some(&self.worker.agent()));
            if !self.worker.is_attached() {
                self.active_agent = self.worker.agent();
            }
            changed = true;
        }
        changed
    }

    /// Remove everything that floats above the composer. A session switch and
    /// opening the overview both own the keyboard, so no picker may stay open
    /// underneath them.
    fn close_overlays(&mut self) {
        self.command_popup.popup_mut().close();
        self.model_picker = None;
        self.effort_picker = None;
        self.agent_picker = None;
        self.argument_completion = None;
    }

    /// Save the app-owned transcript so a real session handoff can restore it
    /// exactly, including the composer draft for this view.
    fn take_session_view(&mut self) -> SavedSessionView {
        let cursor = self.input.cursor();
        SavedSessionView {
            session_id: self.session_id.clone(),
            messages: std::mem::replace(&mut self.messages, MessageList::new(self.theme)),
            scroll: std::mem::replace(&mut self.scroll, ScrollBox::new()),
            activities: std::mem::take(&mut *self.activities.borrow_mut()),
            markdown_masks: std::mem::take(&mut *self.markdown_masks.borrow_mut()),
            markdown_images: std::mem::take(&mut *self.markdown_images.borrow_mut()),
            shell_blocks: std::mem::take(&mut *self.shell_blocks.borrow_mut()),
            assistant_index: self.assistant_index,
            assistant_text: std::mem::take(&mut self.assistant_text),
            assistant_width: self.assistant_width,
            current_activity: self.current_activity,
            thought_block: self.thought_block,
            turn_prose: self.turn_prose,
            thought_text: std::mem::take(&mut self.thought_text),
            thought_started: self.thought_started,
            tool_items: std::mem::take(&mut self.tool_items),
            history_blocks: std::mem::take(&mut *self.history_blocks.borrow_mut()),
            replayed_assistants: std::mem::take(&mut self.replayed_assistants),
            history_seen: std::mem::take(&mut self.history_seen),
            context_tokens: self.context_tokens,
            activity: std::mem::take(&mut self.activity),
            input_text: self.input.content(),
            input_cursor: cursor,
        }
    }

    fn restore_session_view(&mut self, saved: SavedSessionView) {
        self.messages = saved.messages;
        self.scroll = saved.scroll;
        *self.activities.borrow_mut() = saved.activities;
        *self.markdown_masks.borrow_mut() = saved.markdown_masks;
        *self.markdown_images.borrow_mut() = saved.markdown_images;
        *self.shell_blocks.borrow_mut() = saved.shell_blocks;
        self.image_viewer = None;
        self.activity_areas.borrow_mut().clear();
        self.transcript_snapshot = RefCell::new(TranscriptSnapshot::default());
        self.selection = SelectionState::default();
        self.assistant_index = saved.assistant_index;
        self.assistant_text = saved.assistant_text;
        self.assistant_width = saved.assistant_width;
        self.assistant_dirty = false;
        self.current_activity = saved.current_activity;
        self.thought_block = saved.thought_block;
        self.turn_prose = saved.turn_prose;
        self.thought_text = saved.thought_text;
        self.thought_started = saved.thought_started;
        self.tool_items = saved.tool_items;
        *self.history_blocks.borrow_mut() = saved.history_blocks;
        self.replayed_assistants = saved.replayed_assistants;
        self.history_seen = saved.history_seen;
        self.context_tokens = saved.context_tokens;
        self.activity = saved.activity;
        self.input
            .set_content(&saved.input_text, saved.input_cursor);
        self.input_state.clear_undo();
        self.sync_scene();
        self.sync_command_popup();
        self.refresh_input_color();
        self.sync_composer_snapshot();
    }

    /// Replace the transcript with a replay of the worker's current session.
    /// The session handle is the worker's; opening the file again would create
    /// a second writer.
    fn begin_fresh_view(&mut self, view: &SessionView) {
        self.messages = MessageList::new(self.theme);
        self.activities.borrow_mut().clear();
        self.markdown_masks.borrow_mut().clear();
        self.markdown_images.borrow_mut().clear();
        self.image_viewer = None;
        self.shell_blocks.borrow_mut().clear();
        self.activity_areas.borrow_mut().clear();
        self.transcript_snapshot = RefCell::new(TranscriptSnapshot::default());
        self.selection = SelectionState::default();
        self.scroll = ScrollBox::new();
        self.assistant_index = None;
        self.assistant_text.clear();
        self.assistant_width = 0;
        self.assistant_dirty = false;
        self.current_activity = None;
        self.thought_block = None;
        self.turn_prose = false;
        self.thought_text.clear();
        self.thought_started = None;
        self.tool_items.clear();
        self.history_blocks.borrow_mut().clear();
        self.replayed_assistants.clear();
        self.history_seen.clear();
        self.context_tokens = 0;
        self.activity = "ready".to_string();
        // The same replay path a resumed session uses at startup: messages and
        // persisted history notes in path order.
        self.replay_session();
        self.scroll.scroll_to_bottom();
        self.input.set_content("", Position::new(0, 0));
        self.input_state.clear_undo();
        self.sync_command_popup();
        self.refresh_input_color();
        self.sync_composer_snapshot();
        self.apply_session_metadata(view);
        if view.attached {
            self.note(format!(
                "switched to subagent: {} · Alt+Left returns",
                view.description.as_deref().unwrap_or(&view.id)
            ));
        } else if view.parent_id.is_some() {
            self.note("returned to the parent session");
        }
    }

    /// Point the app-side identity at the worker's current session. Called
    /// after both a replay and a restored view.
    fn apply_session_metadata(&mut self, view: &SessionView) {
        self.session_id = view.id.clone();
        self.cwd = self
            .worker
            .state_json()
            .get("cwd")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        self.model = self.worker.model();
        self.effort = self.worker.effort();
        self.active_agent = self.worker.agent();
        self.agent
            .refresh(self.worker.agents(), Some(&self.active_agent));
        self.busy = false;
        self.shell_running = false;
        self.close_overlays();
        self.subagent_panel.reset();
        if !view.attached && self.worker.pending_background() > 0 {
            self.resume_root_background();
        }
    }

    fn resume_root_background(&self) {
        let worker = self.worker.clone();
        tokio::spawn(async move {
            if let Err(error) = worker.resume_root_background().await {
                tracing::warn!(%error, "could not resume the root background result");
            }
        });
    }

    /// A real handoff: the worker's active session changes, and the app saves
    /// the view it leaves. Refused while a run or shell command is active, so
    /// there is never a second writer or a half-rendered stream.
    fn switch_to_session(&mut self, session_id: &str) -> bool {
        if self.busy || self.shell_running {
            self.note("cannot switch sessions while a run is active");
            return false;
        }
        if session_id == self.session_id {
            self.subagent_panel.close();
            return true;
        }
        let saved = self.take_session_view();
        match self.worker.attach_session(session_id) {
            Ok(view) => {
                self.session_stack.push(saved);
                self.begin_fresh_view(&view);
                true
            }
            Err(error) => {
                self.restore_session_view(saved);
                self.note(format!("!! {error}"));
                false
            }
        }
    }

    /// Alt+Left and `/parent`: pop the saved view, or attach the session's
    /// recorded parent when this view was reached without a saved stack.
    fn return_to_parent(&mut self) {
        if self.busy || self.shell_running {
            self.note("cannot switch sessions while a run is active");
            return;
        }
        self.leave_shell_mode();
        if let Some(saved) = self.session_stack.pop() {
            let target = saved.session_id.clone();
            let current = self.take_session_view();
            match self.worker.attach_session(&target) {
                Ok(view) => {
                    self.restore_session_view(saved);
                    self.apply_session_metadata(&view);
                    if !view.attached {
                        self.note("returned to the parent session");
                    }
                }
                Err(error) => {
                    self.session_stack.push(saved);
                    self.restore_session_view(current);
                    self.note(format!("!! {error}"));
                }
            }
            return;
        }
        let Some(parent_id) = self.worker.session_view().parent_id else {
            self.note("no parent session; this is the root");
            return;
        };
        let current = self.take_session_view();
        match self.worker.attach_session(&parent_id) {
            Ok(view) => self.begin_fresh_view(&view),
            Err(error) => {
                self.restore_session_view(current);
                self.note(format!("!! {error}"));
            }
        }
    }

    /// Open the overview at the visual end of the composer and close every
    /// overlay that could otherwise steal the first key.
    fn open_subagent_panel(&mut self) {
        self.close_overlays();
        self.selection.cancel();
        self.leave_shell_mode();
        self.subagent_panel.open();
        self.refresh_subagent_rows(true);
    }

    /// The overview shows direct children of the session on screen. Nested
    /// descendants appear after switching into a child, where they become that
    /// child's direct children.
    fn refresh_subagent_rows(&mut self, with_history: bool) {
        let current = self.worker.session_id();
        let live: Vec<_> = self
            .worker
            .subagent_snapshot()
            .into_iter()
            .filter(|row| row.parent_session_id == current)
            .collect();
        self.subagent_panel.refresh_live(&live);
        if !with_history {
            return;
        }
        let live_ids: std::collections::HashSet<String> =
            live.iter().map(|row| row.session_id.clone()).collect();
        let history = self
            .worker
            .session_children(&current)
            .into_iter()
            .filter(|info| !live_ids.contains(&info.id))
            .map(|info| {
                let status = self.worker.session_status(&info.id);
                (1u32, info, status)
            })
            .collect();
        self.subagent_panel
            .merge_history(history, &live_ids, Instant::now());
    }

    fn interrupt_selected_subagent(&mut self) {
        let Some(row) = self.subagent_panel.selected_row().cloned() else {
            return;
        };
        if !row.state.is_active() {
            self.note("subagent is no longer running");
            return;
        }
        if self.worker.cancel_subagent(&row.session_id) {
            self.note(format!("interrupting subagent: {}", row.description));
        } else {
            self.note("the subagent already finished");
            self.refresh_subagent_rows(true);
        }
    }

    fn switch_from_preview(&mut self) {
        let Some(row) = self.subagent_panel.selected_row().cloned() else {
            return;
        };
        if row.state.is_active() {
            self.note("interrupt the subagent before switching to its session");
            return;
        }
        self.switch_to_session(&row.session_id);
    }

    /// The panel owns the keyboard while it is open. Ctrl chords must be routed
    /// here before `handle_overlay_key`, which rejects them.
    fn handle_subagent_panel_key(&mut self, key: KeyEvent) -> bool {
        let preview = self.subagent_panel.is_preview();
        match panel_key(key, preview) {
            PanelKey::Close => self.subagent_panel.close(),
            PanelKey::ClosePreview => self.subagent_panel.close_preview(),
            PanelKey::Next if preview => self.subagent_panel.preview_scroll_down(),
            PanelKey::Next => self.subagent_panel.select_next(),
            PanelKey::Previous if preview => self.subagent_panel.preview_scroll_up(),
            PanelKey::Previous => self.subagent_panel.select_previous(),
            PanelKey::PageDown if preview => self.subagent_panel.preview_page_down(),
            PanelKey::PageDown => self.subagent_panel.select_page(1),
            PanelKey::PageUp if preview => self.subagent_panel.preview_page_up(),
            PanelKey::PageUp => self.subagent_panel.select_page(-1),
            PanelKey::Open => {
                if let Some(row) = self.subagent_panel.selected_row().cloned() {
                    self.subagent_panel.open_preview(&row, self.theme);
                }
            }
            PanelKey::Cancel => self.interrupt_selected_subagent(),
            PanelKey::Filter => self.subagent_panel.toggle_filter(),
            PanelKey::Switch => self.switch_from_preview(),
            PanelKey::Retry => {
                if let Some(error) = self.subagent_panel.retry_preview(self.theme) {
                    self.note(error.message());
                }
            }
            PanelKey::Ignore => {}
        }
        true
    }

    fn draw(&mut self, terminal: &mut ratatui::DefaultTerminal) -> io::Result<()> {
        // Table layout needs the width the transcript will actually use. The
        // assistant block is rebuilt here when the terminal is resized, before
        // the frame is drawn, so a table does not stay laid out for the old
        // width.
        let screen = terminal.backend().size()?;
        let margin = if screen.width >= 100 { 3 } else { 1 };
        // The transcript's scroll box steals its rightmost column when the
        // content overflows vertically. Reserve that column up front so a table
        // laid out here never runs under the scrollbar and wraps at the edge.
        let content_width = screen.width.saturating_sub(margin * 2).saturating_sub(1);
        self.ensure_assistant_layout(content_width);
        let viewer = self.prepare_image_viewer(screen);
        self.flush_image_transmissions()?;
        terminal.draw(|frame| {
            let screen_area = frame.area();
            // OpenCode's airy edge: a few columns of terminal background on
            // either side of every surface, narrowed on small terminals.
            let margin = if screen_area.width >= 100 { 3 } else { 1 };
            let area = screen_area.inner(Margin {
                vertical: 0,
                horizontal: margin,
            });
            // The splash composer is narrower than the screen, so the input
            // must be measured at the width it is actually rendered into.
            // Measuring at the screen width lets a draft run past the panel
            // edge and be clipped for the first third of the overflow before
            // the field decides to wrap and grow.
            let splash = self.scene == Scene::Splash;
            let input_width = composer_input_width(area.width, splash);
            let input_height = self.input.required_height(input_width);
            let subagent_open = !splash && self.subagent_panel.is_open();
            let footer_height = self.slot_height(&self.footer_lines);
            let composer_height = self.slot_height(&self.composer_lines);

            let transcript_area;
            let pane_area;
            let panel_area;
            let below_status_area;
            let footer_area;
            let composer_slot_area;

            if splash {
                // The home scene is a block of its own: mascot, wordmark,
                // caption and a narrow composer, centred as one group. The
                // normal screen pins the composer to the bottom; the splash
                // deliberately does not.
                let panel_height = composer_panel_height(input_height);
                let slots_height = footer_height.saturating_add(composer_height);
                let usable = area.height.saturating_sub(slots_height);
                // A growing multi-line draft must not push the composer off
                // the screen. Prefer the full art, then the mascot and mark
                // without the caption, then the one-line fallback.
                let below_status = 1;
                let max_content = usable
                    .saturating_sub(panel_height)
                    .saturating_sub(below_status);
                let (content_height, art_gap) =
                    if splash::content_height() <= max_content.saturating_sub(1) {
                        (splash::content_height(), 1)
                    } else if splash::short_content_height() <= max_content {
                        (splash::short_content_height(), 0)
                    } else {
                        (splash::content_height().min(max_content), 1)
                    };
                let group_height = content_height
                    .saturating_add(art_gap)
                    .saturating_add(panel_height)
                    .saturating_add(below_status);
                let top = usable.saturating_sub(group_height) / 2;
                let bottom = usable.saturating_sub(top).saturating_sub(group_height);
                let chunks = Layout::vertical([
                    Constraint::Length(top),
                    Constraint::Length(content_height),
                    Constraint::Length(art_gap),
                    Constraint::Length(panel_height),
                    Constraint::Length(below_status),
                    Constraint::Length(bottom),
                    Constraint::Length(footer_height),
                    Constraint::Length(composer_height),
                ])
                .split(area);
                transcript_area = chunks[1];
                pane_area = Rect::default();
                let width = input_width;
                let x = area.x + area.width.saturating_sub(width) / 2;
                panel_area = Rect {
                    x,
                    width,
                    ..chunks[3]
                };
                below_status_area = Rect {
                    x: panel_area.x,
                    width: panel_area.width,
                    ..chunks[4]
                };
                footer_area = chunks[6];
                composer_slot_area = chunks[7];
            } else {
                let pane_height = self.pane_height();
                let desired_panel = if subagent_open {
                    self.subagent_panel.desired_height(area.width)
                } else {
                    composer_panel_height(input_height)
                };
                // The panel, panes, below status and plugin slots are fixed;
                // the transcript keeps at least three rows. The overview
                // pushes the transcript up instead of covering it.
                let other_fixed = pane_height
                    .saturating_add(1)
                    .saturating_add(footer_height)
                    .saturating_add(composer_height);
                let panel_height = if subagent_open {
                    clamp_panel_height(desired_panel, area.height, other_fixed)
                } else {
                    desired_panel
                };
                let chunks = Layout::vertical([
                    Constraint::Min(3),
                    Constraint::Length(pane_height),
                    // The composer panel, or the subagent overview in its
                    // place.
                    Constraint::Length(panel_height),
                    // Everything else the old status rows carried lives below
                    // the composer, led by the spinner.
                    Constraint::Length(1),
                    Constraint::Length(footer_height),
                    Constraint::Length(composer_height),
                ])
                .split(area);
                transcript_area = chunks[0];
                pane_area = chunks[1];
                panel_area = chunks[2];
                below_status_area = chunks[3];
                footer_area = chunks[4];
                composer_slot_area = chunks[5];
            }

            let input_area = Rect {
                y: panel_area.y.saturating_add(COMPOSER_EDGE_ROWS / 2),
                height: input_height,
                ..panel_area
            };
            let composer_status_area = Rect {
                y: input_area
                    .y
                    .saturating_add(input_height)
                    .saturating_add(COMPOSER_GAP_ROWS),
                height: COMPOSER_STATUS_ROWS,
                ..panel_area
            };
            let composer_gap_area = Rect {
                y: input_area.y.saturating_add(input_height),
                height: COMPOSER_GAP_ROWS,
                ..panel_area
            };
            if !subagent_open {
                self.input_area = input_area;
            }

            if self.theme.bg != Color::Reset {
                frame.render_widget(
                    ratatui::widgets::Block::default().style(Style::default().bg(self.theme.bg)),
                    screen_area,
                );
            }
            if splash {
                // The splash replaces the transcript rather than decorating
                // its empty state: no transcript blocks, no selection
                // snapshot behind the mascot and wordmark.
                *self.transcript_snapshot.borrow_mut() = TranscriptSnapshot::default();
                splash::render(
                    transcript_area,
                    frame.buffer_mut(),
                    self.theme,
                    self.mascot_blink,
                );
            } else {
                let transcript = Transcript::new(
                    &self.messages,
                    &self.activities,
                    &self.shell_blocks,
                    &self.history_blocks,
                    &self.markdown_masks,
                    &self.markdown_images,
                    &self.activity_areas,
                    &self.transcript_snapshot,
                    self.theme,
                    self.theme.secondary,
                );
                self.scroll
                    .render(transcript_area, frame.buffer_mut(), &transcript);
                self.paint_selection(frame.buffer_mut());
            }
            if pane_area.height > 0 {
                self.render_panes(pane_area, frame.buffer_mut());
            }
            if subagent_open {
                self.subagent_panel
                    .render(panel_area, frame.buffer_mut(), self.theme);
            } else {
                self.render_composer_edge(panel_area, Edge::Top, frame.buffer_mut());
                (&self.input).render(input_area, frame.buffer_mut());
                self.render_composer_gap(composer_gap_area, frame.buffer_mut());
                self.render_composer_status(composer_status_area, frame.buffer_mut());
                self.render_composer_edge(panel_area, Edge::Bottom, frame.buffer_mut());
            }
            if splash {
                self.render_splash_footer(below_status_area, frame.buffer_mut());
            } else {
                self.render_below_status(below_status_area, frame.buffer_mut());
            }
            if footer_height > 0 {
                self.render_slot_lines(footer_area, frame.buffer_mut(), &self.footer_lines);
            }
            if composer_height > 0 {
                self.render_slot_lines(
                    composer_slot_area,
                    frame.buffer_mut(),
                    &self.composer_lines,
                );
            }
            if self.quit_modal {
                self.render_quit_modal(screen_area, frame.buffer_mut());
            } else if !subagent_open {
                // Overlays grow upward from the composer's top edge, so they
                // never cover the input or the statusline inside it.
                let anchor = Rect {
                    y: panel_area.y,
                    ..input_area
                };
                if let Some(picker) = self.model_picker.as_mut() {
                    picker.render(anchor, area, frame.buffer_mut());
                } else if let Some(picker) = self.effort_picker.as_mut() {
                    picker.render(anchor, area, frame.buffer_mut());
                } else if let Some(picker) = self.agent_picker.as_mut() {
                    picker.render(anchor, area, frame.buffer_mut());
                } else if let Some(completion) = self
                    .argument_completion
                    .as_mut()
                    .filter(|completion| completion.popup.is_open())
                {
                    completion.popup.render(anchor, area, frame.buffer_mut());
                } else if self.command_popup.is_visible() {
                    self.command_popup.render(anchor, area, frame.buffer_mut());
                }
                if viewer.is_none()
                    && let Some(position) = self.input.cursor_position(input_area)
                {
                    frame.set_cursor_position(position);
                }
            }
            if let Some(viewer) = &viewer {
                self.render_image_viewer(screen_area, frame.buffer_mut(), viewer);
            }
        })?;
        if let Some(title) = self.pending_title.take() {
            let _ = execute!(io::stdout(), crossterm::terminal::SetTitle(title));
        }
        Ok(())
    }

    /// Plugin slot lines are a small footer, capped so a chatty extension
    /// cannot squeeze the transcript away.
    fn slot_height(&self, lines: &[String]) -> u16 {
        lines.len().min(6) as u16
    }

    fn render_slot_lines(&self, area: Rect, buf: &mut Buffer, lines: &[String]) {
        let style = Style::default().fg(self.theme.text_muted).bg(self.theme.bg);
        for (offset, line) in lines.iter().take(area.height as usize).enumerate() {
            let row = Rect {
                y: area.y + offset as u16,
                height: 1,
                ..area
            };
            Paragraph::new(Line::from(Span::styled(
                truncate_width(&format!(" {line}"), area.width as usize),
                style,
            )))
            .style(Style::default().bg(self.theme.bg))
            .render(row, buf);
        }
    }

    /// A centered confirmation over a dimmed screen. The modal owns the
    /// keyboard until the user confirms or dismisses it.
    fn render_quit_modal(&self, area: Rect, buf: &mut Buffer) {
        for y in area.y..area.y.saturating_add(area.height) {
            for x in area.x..area.x.saturating_add(area.width) {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_style(cell.style().add_modifier(Modifier::DIM));
                }
            }
        }
        let width = area.width.saturating_sub(16).clamp(24, 56).min(area.width);
        let height = 4.min(area.height);
        let rect = Rect {
            x: area.x + area.width.saturating_sub(width) / 2,
            y: area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        };
        Clear.render(rect, buf);
        let block = Block::bordered()
            .border_style(Style::default().fg(self.theme.primary))
            .style(Style::default().bg(self.theme.element_bg));
        let text = Text::from(vec![
            Line::from("Do you want to quit?"),
            Line::from("Confirm by pressing ^C again."),
        ]);
        Paragraph::new(text)
            .block(block)
            .alignment(Alignment::Center)
            .style(
                Style::default()
                    .fg(self.theme.text)
                    .bg(self.theme.element_bg),
            )
            .render(rect, buf);
    }

    /// A half-block edge gives the composer panel a half-row transition to the
    /// terminal background instead of a full blank line. The tint is the
    /// palette-derived `element_bg`, so the panel and its edge agree.
    fn render_composer_edge(&self, panel: Rect, edge: Edge, buf: &mut Buffer) {
        if panel.width == 0 || panel.height < COMPOSER_EDGE_ROWS {
            return;
        }
        let y = match edge {
            Edge::Top => panel.y,
            Edge::Bottom => panel.y.saturating_add(panel.height).saturating_sub(1),
        };
        let glyph = match edge {
            // The lower half is the panel, joining the interior below it.
            Edge::Top => '▄',
            // The upper half is the panel, joining the interior above it.
            Edge::Bottom => '▀',
        };
        let style = Style::default().fg(self.theme.element_bg);
        for x in panel.x..panel.x.saturating_add(panel.width) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char(glyph);
                cell.set_style(style);
            }
        }
    }

    /// A blank panel row between the input and the statusline. It carries the
    /// left rail so the vertical line is continuous through the gap, but it
    /// never touches the half-block edge rows above and below.
    fn render_composer_gap(&self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 || area.width == 0 {
            return;
        }
        let theme = self.theme;
        let background = Style::default().bg(theme.element_bg);
        for y in area.y..area.y.saturating_add(area.height) {
            for x in area.x..area.x.saturating_add(area.width) {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_char(' ');
                    cell.set_style(background);
                }
            }
        }
        let border_color = composer_border(
            theme,
            self.shell_mode,
            &self.input.content(),
            self.input_state.history.current_is_sent(),
        );
        for y in area.y..area.y.saturating_add(area.height) {
            if let Some(cell) = buf.cell_mut((area.x, y)) {
                cell.set_char('┃');
                cell.set_style(Style::default().fg(border_color).bg(theme.element_bg));
            }
        }
    }

    /// The agent · activity · model · provider · effort line on the composer
    /// panel's bottom interior row. Empty segments are omitted and the text is
    /// truncated to the panel width.
    fn render_composer_status(&self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 || area.width < 4 {
            return;
        }
        let theme = self.theme;
        let background = Style::default().bg(theme.element_bg);
        for x in area.x..area.x.saturating_add(area.width) {
            if let Some(cell) = buf.cell_mut((x, area.y)) {
                cell.set_char(' ');
                cell.set_style(background);
            }
        }
        let border_color = composer_border(
            theme,
            self.shell_mode,
            &self.input.content(),
            self.input_state.history.current_is_sent(),
        );
        if let Some(cell) = buf.cell_mut((area.x, area.y)) {
            cell.set_char('┃');
            cell.set_style(Style::default().fg(border_color).bg(theme.element_bg));
        }

        // "ready" is noise: idle means no activity segment at all.
        let items = self.status_items();
        let fitted = fit_composer_statusline(&items, area.width.saturating_sub(3) as usize);
        let mut remaining = area.width.saturating_sub(3) as usize;
        let mut spans = Vec::new();
        for (index, item) in fitted.iter().enumerate() {
            if index > 0 {
                push_status_span(
                    &mut spans,
                    STATUS_SEPARATOR,
                    theme.text_muted,
                    &mut remaining,
                );
            }
            let color = if item.id == "agent" {
                theme.accent
            } else {
                theme.text_muted
            };
            push_status_span(&mut spans, &item.text, color, &mut remaining);
        }
        let line = Line::from(spans);
        let row = Rect {
            x: area.x.saturating_add(2),
            width: area.width.saturating_sub(3),
            height: 1,
            ..area
        };
        Paragraph::new(line).style(background).render(row, buf);
    }

    /// The splash's below-composer row is the focused path, centred under the
    /// narrow composer, rather than the normal right-aligned status items.
    fn render_splash_footer(&self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 {
            return;
        }
        let line = Line::from(Span::styled(
            shorten_home(&self.cwd),
            Style::default().fg(self.theme.text_muted),
        ));
        Paragraph::new(line)
            .alignment(Alignment::Center)
            .style(Style::default().bg(self.theme.bg))
            .render(area, buf);
    }

    /// The row below the composer: the spinner keeps the left edge, and every
    /// built-in item is right-aligned. A plugin may still ask for a left item,
    /// but the default screen has only the spinner on the left.
    fn render_below_status(&self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 {
            return;
        }
        let theme = self.theme;
        let busy = self.busy || self.shell_running;
        let spinner = spinner_width(&self.spinner_spec).min(area.width);
        let spinner_color = self
            .spinner_spec
            .color
            .as_deref()
            .and_then(parse_hex_color)
            .unwrap_or(theme.primary);
        if busy {
            let elapsed = self.spinner_started.elapsed();
            let frame = self.spinner_spec.frame_at(elapsed);
            let colors = self.spinner_spec.frame_colors_at(elapsed);
            for (offset, cell) in frame.chars().take(spinner as usize).enumerate() {
                let color = colors
                    .and_then(|colors| colors.get(offset))
                    .and_then(|color| parse_hex_color(color))
                    .unwrap_or(spinner_color);
                if let Some(cell_buf) = buf.cell_mut((area.x + offset as u16, area.y)) {
                    cell_buf.set_char(cell);
                    cell_buf.set_style(Style::default().fg(color));
                }
            }
        }

        // The status row is another palette surface: thinking is the primary
        // orange, a finished/idle session is the success green, a `!` line is
        // purple, and a paused follow mode is blue.
        let following = self.scroll.is_following();
        let base = if self.busy {
            theme.primary
        } else if self.shell_running {
            theme.accent
        } else if !following {
            theme.secondary
        } else {
            theme.success
        };
        let items = self.status_items();
        let below = below_status(&items, area.width as usize, spinner as usize);

        if !below.left.is_empty() {
            let left_area = Rect {
                x: area.x.saturating_add(spinner),
                width: area.width.saturating_sub(spinner),
                height: 1,
                ..area
            };
            Paragraph::new(Line::from(Span::styled(
                below.left,
                Style::default().fg(theme.text_muted),
            )))
            .style(Style::default().bg(theme.bg))
            .render(left_area, buf);
        }

        if !below.right.is_empty() {
            let mut spans = Vec::new();
            for (index, item) in below.right.iter().enumerate() {
                if index > 0 {
                    spans.push(Span::styled(
                        STATUS_SEPARATOR,
                        Style::default().fg(theme.text_muted),
                    ));
                }
                let color = match item.id.as_str() {
                    // The path and session are context, not state: keep the
                    // muted tone they had when they lived on the left.
                    "path" | "session" => theme.text_muted,
                    _ => base,
                };
                spans.push(Span::styled(
                    item.text.trim().to_string(),
                    Style::default().fg(color),
                ));
            }
            // The trailing space keeps the rightmost item off the terminal
            // edge, as the old right block did.
            spans.push(Span::styled(" ", Style::default().fg(base)));
            Paragraph::new(Line::from(spans))
                .alignment(Alignment::Right)
                .style(Style::default().bg(theme.bg))
                .render(area, buf);
        }

        // A copied-to-clipboard confirmation is a transient toast, not a
        // status item. It appears once, centred over the row, and never joins
        // the path/session block.
        if let Some(flash) = self.flash_text() {
            let flash = truncate_width(flash, area.width as usize);
            let width = display_width(&flash).min(area.width as usize) as u16;
            if width > 0 {
                let rect = Rect {
                    x: area
                        .x
                        .saturating_add(centered_x(area.width as usize, width as usize) as u16),
                    y: area.y,
                    width,
                    height: 1,
                };
                Paragraph::new(Line::from(Span::styled(
                    flash,
                    Style::default().fg(theme.text_muted).bg(theme.bg),
                )))
                .style(Style::default().bg(theme.bg))
                .render(rect, buf);
            }
        }
    }

    /// Route one terminal event and report whether it needs a frame now or
    /// merely contributed to the pending wheel scroll.
    fn on_terminal_event(&mut self, event: Event) -> TerminalEffect {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                self.on_key(key);
                TerminalEffect::Immediate
            }
            Event::Paste(text) => {
                let _ = self
                    .input_state
                    .insert_str(&mut self.input, &text.replace('\r', "\n"));
                self.sync_command_popup();
                self.refresh_input_color();
                self.sync_composer_snapshot();
                TerminalEffect::Immediate
            }
            Event::Mouse(mouse) => self.on_mouse(mouse),
            _ => TerminalEffect::Immediate,
        }
    }

    /// Apply the wheel rows gathered during this loop iteration.
    ///
    /// The delta is clamped to two viewport heights so a burst of thousands of
    /// notches cannot jump the transcript thousands of lines. `ScrollBox`
    /// clamps again at the top and bottom.
    fn apply_pending_scroll(&mut self) {
        if self.scroll_accumulator.is_empty() {
            return;
        }
        let max_rows = self.scroll.viewport_height().saturating_mul(2);
        let rows = self.scroll_accumulator.take(max_rows);
        if rows > 0 {
            self.scroll.scroll_up(rows as u16);
        } else if rows < 0 {
            self.scroll.scroll_down(rows.unsigned_abs() as u16);
        }
    }

    /// The wheel scrolls the transcript. Mouse capture is on, so the terminal
    /// does not turn the wheel into Up/Down and into composer history.
    ///
    /// Scrolling cancels a selection. The highlight is painted in screen
    /// coordinates, so leaving it behind after the text moves would promise a
    /// copy of whatever happened to be under it afterwards.
    ///
    /// Wheel events are folded into the accumulator rather than applied here:
    /// one notch still moves `MOUSE_SCROLL_LINES`, but a burst moves once.
    fn on_mouse(&mut self, mouse: MouseEvent) -> TerminalEffect {
        if self.image_viewer.is_some() {
            if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
                self.image_viewer = None;
            }
            return TerminalEffect::Immediate;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.selection.cancel();
                self.image_click_press = None;
                self.scroll_accumulator.wheel(WheelDirection::Up);
                TerminalEffect::CoalescedScroll
            }
            MouseEventKind::ScrollDown => {
                self.selection.cancel();
                self.image_click_press = None;
                self.scroll_accumulator.wheel(WheelDirection::Down);
                TerminalEffect::CoalescedScroll
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.on_mouse_press(mouse);
                TerminalEffect::Immediate
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.on_mouse_drag(mouse);
                TerminalEffect::Immediate
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.on_mouse_release(mouse);
                TerminalEffect::Immediate
            }
            _ => TerminalEffect::Immediate,
        }
    }

    /// A left press either starts a click on an activity header or a drag
    /// selection. The click is not acted on until release, so a press that
    /// turns into a drag never toggles anything.
    fn on_mouse_press(&mut self, mouse: MouseEvent) {
        let snapshot = self.transcript_snapshot.borrow();
        let Some(pos) = snapshot.position(mouse.column, mouse.row) else {
            self.selection.cancel();
            self.image_click_press = None;
            return;
        };
        self.image_click_press = Some((mouse.column, mouse.row));
        let count = next_click(&mut self.last_click, pos);
        if mouse.modifiers.contains(KeyModifiers::SHIFT)
            && let Some(selection) = self.selection.selection()
        {
            self.selection
                .press_selected(Selection::new(selection.anchor, pos));
            return;
        }
        match count {
            2 => match snapshot.word_selection(pos) {
                Some(selection) => self.selection.press_selected(selection),
                None => self.selection.press(pos),
            },
            3 => match snapshot.block_selection(pos) {
                Some(selection) => self.selection.press_selected(selection),
                None => self.selection.press(pos),
            },
            _ => self.selection.press(pos),
        }
    }

    fn on_mouse_drag(&mut self, mouse: MouseEvent) {
        let snapshot = self.transcript_snapshot.borrow();
        let Some(pos) = snapshot.clamp(mouse.column, mouse.row) else {
            return;
        };
        self.selection.drag(pos);
    }

    /// A real drag copies its selection as soon as the button is released. A
    /// click without movement keeps the existing activity-header toggle.
    fn on_mouse_release(&mut self, mouse: MouseEvent) {
        let press = self.image_click_press.take();
        if let Some(selection) = self.selection.release() {
            let text = self.transcript_snapshot.borrow().selection_text(selection);
            if !text.is_empty() {
                self.copy_to_clipboard(&text);
            }
            return;
        }
        if press == Some((mouse.column, mouse.row)) && self.open_image_at(mouse.column, mouse.row) {
            return;
        }
        self.toggle_activity_at(mouse.column, mouse.row);
    }

    fn copy_to_clipboard(&mut self, text: &str) {
        // The composer's sink: OSC 52 for terminals behind SSH, plus one
        // arboard write on a worker, sharing the outstanding-write counter
        // with a yank. No second clipboard handle is opened.
        self.kill_sink().copy(text);
        self.flash = Some((
            format!("Copied {} chars", text.chars().count()),
            Instant::now(),
        ));
    }

    fn paint_selection(&self, buf: &mut Buffer) {
        let Some(selection) = self.selection.selection() else {
            return;
        };
        // The selection background comes from the theme, with the element
        // background as the text colour so it stays legible on the accent.
        let style = Style::default()
            .fg(self.theme.element_bg)
            .bg(self.theme.secondary);
        self.transcript_snapshot
            .borrow()
            .paint_selection(selection, buf, style);
    }

    /// A click toggles a turn summary or an activity item. The areas and row
    /// targets come from the last draw, so they match what is on screen.
    fn toggle_activity_at(&mut self, column: u16, row: u16) {
        let areas: Vec<(usize, activity::ActivityArea)> = self
            .activity_areas
            .borrow()
            .iter()
            .map(|(index, area)| (*index, area.clone()))
            .collect();
        for (index, area) in areas {
            if column < area.rect.x
                || column >= area.rect.x.saturating_add(area.rect.width)
                || row < area.rect.y
                || row >= area.rect.y.saturating_add(area.rect.height)
            {
                continue;
            }
            let row = usize::from(row.saturating_sub(area.rect.y));
            let hit = area.hits.get(row).copied().flatten();
            if let Some(activity) = self.activities.borrow_mut().get_mut(&index) {
                match hit {
                    Some(ActivityHit::Summary) => activity.toggle_summary(),
                    Some(ActivityHit::Item(item)) => activity.toggle_item(item),
                    None => {}
                }
            }
            break;
        }
    }

    /// The status flash only while it is fresh. The row itself is permanent;
    /// the flash shares it for a moment instead of adding a row.
    fn flash_text(&self) -> Option<&str> {
        self.flash
            .as_ref()
            .filter(|(_, started)| started.elapsed() < FLASH_DURATION)
            .map(|(text, _)| text.as_str())
    }

    fn on_key(&mut self, key: KeyEvent) {
        // The enlarged image viewer is a modal: Esc, Enter or q closes it and
        // other keys are swallowed so the composer cannot change behind it.
        if self.image_viewer.is_some() {
            if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                self.image_viewer = None;
            }
            return;
        }
        // The quit confirmation owns the keyboard: ^C confirms, anything else
        // dismisses and is consumed without reaching the composer.
        if self.quit_modal {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                self.should_quit = true;
            } else {
                self.quit_modal = false;
            }
            return;
        }
        // The overview owns the keyboard while it is open. Its Ctrl chords
        // (`^D`, `^A`, `^C`) must be routed before `handle_overlay_key`, which
        // rejects every Ctrl chord.
        if self.subagent_panel.is_open() {
            self.handle_subagent_panel_key(key);
            return;
        }
        // A visible overlay owns its navigation and acceptance keys before
        // Scheme bindings, history or cursor movement can see them.
        if self.handle_overlay_key(key) {
            self.refresh_input_color();
            self.sync_composer_snapshot();
            return;
        }
        // Alt+Left is the return gesture for a switched session. It is not a
        // word-motion key here; `/parent` is the typed equivalent.
        if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Left {
            self.return_to_parent();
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
                // A Scheme key can edit the composer through the action queue.
                // The snapshot is current, and the done signal tells the UI to
                // drain the actions the handler enqueued.
                self.sync_composer_snapshot();
                let worker = self.worker.clone();
                let tx = self.repl_tx.clone();
                let done = self.scheme_done_tx.clone();
                tokio::spawn(async move {
                    if let Some(Ok(text)) = scheme.run_key(&name).await {
                        let _ = tx.send(text);
                    }
                    // A key handler can call `(history/append! ...)`; persist
                    // it now rather than waiting for the status sampler.
                    worker.flush_history();
                    let _ = done.send(());
                });
                return;
            }
        }
        // Escape and Backspace at the very start leave shell mode. The mode
        // has no visible `!`, so Backspace is the gesture that backs out of it;
        // the key is consumed rather than editing a command that is not there.
        if self.shell_mode
            && !key
                .modifiers
                .intersects(KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            match key.code {
                KeyCode::Esc => {
                    self.leave_shell_mode();
                    self.sync_composer_snapshot();
                    return;
                }
                KeyCode::Backspace if shell_backspace_exits(self.input.cursor()) => {
                    self.leave_shell_mode();
                    self.sync_composer_snapshot();
                    return;
                }
                _ => {}
            }
        }
        // `!` is a mode trigger only at the start of an empty, unselected
        // composer. Everywhere else it is an ordinary character.
        if !self.shell_mode
            && shell_trigger_key(key)
            && self.input.content().is_empty()
            && !self.input.has_selection()
        {
            self.enter_shell_mode();
            return;
        }
        // Down can only fall through to the editor as a no-op at this
        // boundary; taking it here does not remove a real cursor motion.
        if key.code == KeyCode::Down
            && key.modifiers.is_empty()
            && down_opens_overview(
                &mut self.input,
                &self.input_state,
                self.input_area.width,
                self.shell_mode,
            )
        {
            self.open_subagent_panel();
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('c') => {
                    // A shell command owns its abort flag, separately from a
                    // model run; ^C must reach whichever is actually running.
                    if self.shell_running {
                        self.worker.abort_shell();
                    }
                    if self.busy {
                        self.worker.abort();
                    }
                    if self.busy || self.shell_running {
                        self.activity = "aborting".to_string();
                    } else {
                        self.quit_modal = true;
                    }
                    return;
                }
                // ^L redraws from scratch, which is useful after a terminal
                // multiplexer or a stray external write has damaged the frame.
                KeyCode::Char('l') => {
                    self.clear_screen = true;
                    return;
                }
                // ^Y is an app-level action: it prefers the system clipboard
                // over the controller's kill ring. The read happens on a
                // blocking worker; the result arrives on the clipboard channel
                // and is inserted at the cursor. Intercepting it here keeps
                // `Input::Yank` from running as well.
                KeyCode::Char('y') => {
                    self.request_paste();
                    return;
                }
                // ^V pastes an image from the OS clipboard, saves it under the
                // state images directory and appends an inline preview. Text
                // paste remains ^Y.
                KeyCode::Char('v') => {
                    self.request_image_paste();
                    return;
                }
                // ^U, ^K and the word-kill spellings stay with the controller
                // so they share its kill ring and clipboard sink. ^X remains
                // unbound.
                _ => {}
            }
        }
        let input = Input::from(key);
        match input {
            Input::PageUp => {
                self.selection.cancel();
                self.scroll.page_up();
                return;
            }
            Input::PageDown => {
                self.selection.cancel();
                self.scroll.page_down();
                return;
            }
            _ => {}
        }
        // Word deletion must not initialize the OS clipboard: it is a local
        // edit and arboard may warn on a compositor without data-control,
        // which would corrupt the TUI. Only whole-buffer/line kills mirror.
        let sink = mirrors_clipboard(input).then(|| self.kill_sink());
        let sink = sink.as_ref().map(|sink| sink as &dyn ClipboardSink);
        let outcome = self.input_state.handle_with_clipboard(
            &mut self.input,
            input,
            self.input_area.width,
            sink,
        );
        match outcome {
            InputOutcome::Submit(text) => {
                // The controller already cleared the field and recorded the
                // sent command; `submit` only dispatches it.
                self.sync_command_popup();
                if self.shell_mode {
                    self.submit_shell(text);
                } else {
                    self.submit(text);
                }
                self.refresh_input_color();
            }
            InputOutcome::Edited | InputOutcome::HistoryBrowsing(_) => {
                self.sync_command_popup();
                self.refresh_input_color();
            }
            InputOutcome::Ignored => {}
        }
        self.sync_composer_snapshot();
    }

    /// Publish the composer to the Scheme side before a plugin reads it.
    fn sync_composer_snapshot(&self) {
        let cursor = self.input.cursor();
        let snapshot = ComposerSnapshot {
            text: self.input.content(),
            cursor_row: u16::try_from(cursor.row).unwrap_or(u16::MAX),
            cursor_col: u16::try_from(cursor.col).unwrap_or(u16::MAX),
            selection: self.input.selected_text(),
        };
        self.worker.scheme().host.set_composer(snapshot);
    }

    /// Apply edits a Scheme key handler queued, through the same controller
    /// path a physical key uses so history, the kill ring and clipboard agree.
    fn apply_composer_actions(&mut self) -> bool {
        let actions = self.worker.scheme().host.take_composer_actions();
        if actions.is_empty() {
            return false;
        }
        for action in actions {
            match action {
                ComposerAction::Insert(text) => {
                    let _ = self.input_state.insert_str(&mut self.input, &text);
                }
                ComposerAction::SetText(text) => {
                    let _ = self.input_state.set_text(&mut self.input, &text);
                }
                ComposerAction::KillToLineStart => {
                    self.apply_composer_input(Input::KillToLineStart)
                }
                ComposerAction::KillToLineEnd => self.apply_composer_input(Input::KillToLineEnd),
                ComposerAction::Yank => self.request_paste(),
                ComposerAction::Clear => self.apply_composer_input(Input::ClearAll),
            }
        }
        self.sync_command_popup();
        self.refresh_input_color();
        self.sync_composer_snapshot();
        true
    }

    fn apply_composer_input(&mut self, input: Input) {
        let sink = mirrors_clipboard(input).then(|| self.kill_sink());
        let sink = sink.as_ref().map(|sink| sink as &dyn ClipboardSink);
        let _ = self.input_state.handle_with_clipboard(
            &mut self.input,
            input,
            self.input_area.width,
            sink,
        );
    }

    /// The controller's clipboard sink: mirror each kill to the OS clipboard
    /// without blocking the event loop, and always emit the OSC 52 fallback
    /// for terminals behind SSH.
    fn kill_sink(&self) -> KillSink {
        KillSink {
            backend: Arc::clone(&self.clipboard),
            pending: Arc::clone(&self.clipboard_pending),
        }
    }

    /// Read the clipboard on a blocking worker. The reply carries the ring
    /// fallback so an unavailable or empty clipboard still yanks locally.
    fn request_paste(&self) {
        let backend = Arc::clone(&self.clipboard);
        let fallback = self.input_state.kill.yank().map(ToOwned::to_owned);
        let tx = self.clipboard_tx.clone();
        let gate = Arc::clone(&self.clipboard_pending);
        tokio::task::spawn_blocking(move || {
            let mut pending = lock_pending(&gate.0);
            while *pending > 0 {
                pending = gate
                    .1
                    .wait(pending)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            drop(pending);
            let text = clipboard::paste_or_ring(backend.as_ref(), fallback);
            let _ = tx.send(text);
        });
    }

    fn apply_yank(&mut self, text: Option<String>) {
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            return;
        };
        let _ = self.input_state.insert_str(&mut self.input, &text);
        self.sync_command_popup();
        self.refresh_input_color();
        self.sync_composer_snapshot();
    }

    fn refresh_input_color(&mut self) {
        let content = self.input.content();
        let color = composer_border(
            self.theme,
            self.shell_mode,
            &content,
            self.input_state.history.current_is_sent(),
        );
        self.input.set_border_color(color);
    }

    /// `!` at an empty composer enters shell mode. The marker is not inserted:
    /// the buffer is the command, and the accent border is the only mode
    /// indicator.
    fn enter_shell_mode(&mut self) {
        self.shell_mode = true;
        self.sync_command_popup();
        self.refresh_input_color();
        self.sync_composer_snapshot();
    }

    /// Leaving the mode is not a submit. Any command text stays in the
    /// composer, where it reads as a prompt draft.
    fn leave_shell_mode(&mut self) {
        self.shell_mode = false;
        self.refresh_input_color();
    }

    /// Enter in shell mode runs the command even when it starts with `/`, `,`,
    /// `@` or `!`. An empty Enter just leaves the mode: there is nothing to
    /// run, and a note would repeat that the panel never appeared.
    fn submit_shell(&mut self, command: String) {
        self.leave_shell_mode();
        let command = command.trim().to_string();
        if command.is_empty() {
            return;
        }
        self.shell(command);
    }

    /// Route a key to whichever overlay is visible. Returns whether it was
    /// consumed; unhandled keys fall through to normal text editing.
    fn handle_overlay_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        // Some terminals (and tmux) send LF for Enter, which crossterm reports
        // as Ctrl+J. A visible overlay must treat that as Enter; otherwise the
        // command popup ignores the key and leaves `/model` in the composer.
        let lf_enter =
            key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('j');
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            && !lf_enter
        {
            return false;
        }
        let input = if lf_enter {
            Input::Enter
        } else {
            Input::from(key)
        };
        if self.model_picker.is_some() {
            return self.handle_model_picker_key(input);
        }
        if self.effort_picker.is_some() {
            return self.handle_effort_picker_key(input);
        }
        if self.agent_picker.is_some() {
            return self.handle_agent_picker_key(input);
        }
        if self
            .argument_completion
            .as_ref()
            .is_some_and(|completion| completion.popup.is_open())
        {
            return self.handle_argument_completion_key(input);
        }
        if self.command_popup.is_visible() {
            return match handle_command_popup_input(
                &mut self.input,
                &mut self.input_state,
                &mut self.command_popup,
                input,
            ) {
                CommandPopupResponse::Ignored => false,
                CommandPopupResponse::Consumed => true,
                CommandPopupResponse::Submit(text) => {
                    // Enter ran the completed command, so the composer returns
                    // to empty instead of leaving `/model ` in limbo.
                    self.input.set_content("", Position::new(0, 0));
                    self.input_state.clear_undo();
                    self.sync_command_popup();
                    self.refresh_input_color();
                    self.sync_composer_snapshot();
                    self.submit(text);
                    true
                }
            };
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

    fn handle_effort_picker_key(&mut self, input: Input) -> bool {
        let Some(mut picker) = self.effort_picker.take() else {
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
                self.effort_picker = Some(picker);
                true
            }
            Input::Enter | Input::Tab => {
                let accepted = matches!(picker.handle_input(input), PopupAction::Accept(_));
                if accepted && let Some(level) = model_selection_target(&picker) {
                    self.accept_effort(level);
                    return true;
                }
                self.effort_picker = Some(picker);
                false
            }
            Input::Esc => {
                picker.handle_input(input);
                true
            }
            _ => {
                self.effort_picker = Some(picker);
                false
            }
        }
    }

    fn handle_agent_picker_key(&mut self, input: Input) -> bool {
        let Some(mut picker) = self.agent_picker.take() else {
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
                self.agent_picker = Some(picker);
                true
            }
            Input::Enter | Input::Tab => {
                let accepted = matches!(picker.handle_input(input), PopupAction::Accept(_));
                if accepted && let Some(name) = model_selection_target(&picker) {
                    self.accept_agent(name);
                    return true;
                }
                self.agent_picker = Some(picker);
                false
            }
            Input::Esc => {
                picker.handle_input(input);
                true
            }
            _ => {
                self.agent_picker = Some(picker);
                false
            }
        }
    }

    /// The agent picker is the same list-only popup as the model and effort
    /// pickers. The catalog is display state for now; the async-subagent work
    /// can later replace the current label with a session's own agent id.
    fn open_agent_picker(&mut self) {
        self.subagent_panel.close();
        self.command_popup.popup_mut().close();
        self.argument_completion = None;
        self.model_picker = None;
        self.effort_picker = None;
        let names = self.agent.names().to_vec();
        let current = names.iter().position(|name| name == self.agent.current());
        let mut picker = Popup::new(self.theme, names.into_iter().map(PopupEntry::new).collect());
        picker.set_placement(PopupPlacement::Above);
        picker.set_max_rows(8);
        picker.set_current(current);
        if let Some(current) = current {
            picker.set_selected(current);
        }
        picker.open();
        self.agent_picker = Some(picker);
    }

    fn accept_agent(&mut self, name: String) {
        match self.worker.select_agent(&name) {
            Ok(selected) => {
                self.agent.refresh(self.worker.agents(), Some(&selected));
                self.agent.select(&selected);
                self.active_agent = selected.clone();
                self.note(format!("agent = {selected}"));
            }
            Err(error) => self.note(format!("!! {error}")),
        }
    }

    fn accept_model(&mut self, id: String) {
        match self.worker.select_model(&id) {
            Ok(selection) => {
                self.model = selection.model.clone();
                self.effort = selection.effort.clone().or_else(|| self.worker.effort());
                self.note(model_note(&selection));
            }
            Err(error) => self.note(format!("!! {error}")),
        }
        if !self.busy {
            self.activity = "ready".to_string();
        }
    }

    fn accept_effort(&mut self, level: String) {
        match self.worker.select_effort(&level) {
            Ok(selection) => {
                self.effort = selection.effort.clone();
                self.note(format!(
                    "effort = {} for {}",
                    selection.effort.as_deref().unwrap_or_default(),
                    selection.model
                ));
            }
            Err(error) => self.note(format!("!! {error}")),
        }
        if !self.busy {
            self.activity = "ready".to_string();
        }
    }

    /// Resolve a fuzzy query against the cached catalog, falling back to the
    /// literal text so an exact id not in the cache still reaches the worker.
    fn resolve_model_query(&self, query: &str) -> String {
        if let Some(choice) = self.model_choices.iter().find(|choice| choice.id == query) {
            return choice.id.clone();
        }
        best_model_match(&self.model_choices, query, &self.worker.provider_name())
            .map(|choice| choice.id.clone())
            .unwrap_or_else(|| query.to_string())
    }

    fn apply_model_query(&mut self, query: &str, effort: Option<String>) {
        let model = self.resolve_model_query(query);
        self.apply_model_and_effort(model, effort);
    }

    fn apply_model_and_effort(&mut self, model: String, effort: Option<String>) {
        match self
            .worker
            .select_model_with_effort(&model, effort.as_deref())
        {
            Ok(selection) => {
                self.model = selection.model.clone();
                self.effort = selection.effort.clone().or_else(|| self.worker.effort());
                self.note(model_note(&selection));
            }
            Err(error) => self.note(format!("!! {error}")),
        }
        if !self.busy {
            self.activity = "ready".to_string();
        }
    }

    /// Queue a model+effort command until the catalog is available. `/model
    /// haiku` must still resolve to the best match when the cache is cold.
    fn queue_model_apply(&mut self, query: String, effort: Option<String>) {
        if self.model_choices.is_empty() {
            self.pending_model_apply = Some((query, effort));
            self.request_models(ModelRequest::Cache);
            return;
        }
        self.apply_model_query(&query, effort);
    }

    fn request_models(&mut self, request: ModelRequest) {
        if request == ModelRequest::Picker {
            self.model_picker_pending = true;
        }
        if self.models_loading {
            return;
        }
        self.models_loading = true;
        if request == ModelRequest::Picker {
            self.activity = "loading models".to_string();
        }
        let worker = self.worker.clone();
        let tx = self.model_tx.clone();
        tokio::spawn(async move {
            let result = worker
                .list_models()
                .await
                .map_err(|error| error.to_string());
            let _ = tx.send(result);
        });
    }

    fn open_model_picker(&mut self) {
        self.subagent_panel.close();
        self.command_popup.popup_mut().close();
        self.argument_completion = None;
        self.agent_picker = None;
        self.request_models(ModelRequest::Picker);
    }

    fn current_choice(&self) -> Option<ModelChoice> {
        self.model_choices
            .iter()
            .find(|choice| choice.id == self.model)
            .cloned()
    }

    fn open_effort_picker(&mut self) {
        self.subagent_panel.close();
        self.command_popup.popup_mut().close();
        self.argument_completion = None;
        self.agent_picker = None;
        let Some(choice) = self.current_choice() else {
            self.effort_picker_pending = true;
            self.request_models(ModelRequest::Cache);
            return;
        };
        if choice.efforts.is_empty() {
            self.note(format!(
                "model {} does not advertise reasoning effort",
                choice.id
            ));
            return;
        }
        let effective = choice
            .effort
            .clone()
            .or_else(|| self.effort.clone())
            .or_else(|| choice.default_effort.clone());
        let current = choice
            .efforts
            .iter()
            .position(|level| Some(level) == effective.as_ref());
        let mut picker = Popup::new(
            self.theme,
            choice.efforts.into_iter().map(PopupEntry::new).collect(),
        );
        picker.set_placement(PopupPlacement::Above);
        picker.set_max_rows(8);
        picker.set_current(current);
        if let Some(current) = current {
            picker.set_selected(current);
        }
        picker.open();
        self.effort_picker = Some(picker);
    }

    fn on_models_listed(&mut self, result: Result<Vec<ModelChoice>, String>) {
        self.models_loading = false;
        if !self.busy {
            self.activity = "ready".to_string();
        }
        match result {
            Ok(models) if models.is_empty() => {
                if self.model_picker_pending {
                    self.note(format!(
                        "no models for provider {}",
                        self.worker.provider_name()
                    ));
                }
                self.model_picker_pending = false;
                self.pending_model_apply = None;
                self.effort_picker_pending = false;
            }
            Ok(models) => {
                if let Some(current) = models.iter().find(|choice| choice.current) {
                    self.model = current.id.clone();
                    self.effort = current.effort.clone();
                }
                self.model_choices = models.clone();
                if self.model_picker_pending {
                    self.model_picker = Some(model_picker(self.theme, models));
                    self.model_picker_pending = false;
                }
                if self.effort_picker_pending {
                    self.effort_picker_pending = false;
                    self.open_effort_picker();
                }
                if let Some((query, effort)) = self.pending_model_apply.take() {
                    self.apply_model_query(&query, effort);
                }
                self.sync_argument_completion();
            }
            Err(error) => {
                let wanted = self.model_picker_pending
                    || self.pending_model_apply.is_some()
                    || self.effort_picker_pending;
                if wanted {
                    self.note(format!("could not list models: {error}"));
                }
                self.model_picker_pending = false;
                self.pending_model_apply = None;
                self.effort_picker_pending = false;
            }
        }
    }

    fn sync_command_popup(&mut self) {
        if self.shell_mode
            || self.model_picker.is_some()
            || self.effort_picker.is_some()
            || self.agent_picker.is_some()
        {
            self.command_popup.popup_mut().close();
            self.argument_completion = None;
            return;
        }
        let content = self.input.content();
        self.command_popup.sync_from_input(&content);
        if self.command_popup.is_visible() {
            // An overlay and the overview never share the composer slot. A
            // plugin action can put a slash command in the input while the
            // panel is open; the panel must not hide a visible popup.
            if self.subagent_panel.is_open() {
                self.subagent_panel.close();
            }
            self.argument_completion = None;
        } else {
            self.sync_argument_completion();
        }
    }

    /// Keep the `/model <query>` argument popup in step with the composer. It
    /// is deliberately inert unless the input is exactly a `/model` argument,
    /// so it can never steal keys from a prompt.
    fn sync_argument_completion(&mut self) {
        if self.shell_mode
            || self.model_picker.is_some()
            || self.effort_picker.is_some()
            || self.agent_picker.is_some()
        {
            self.argument_completion = None;
            return;
        }
        let content = self.input.content();
        let Some(argument) = parse_model_argument(&content) else {
            self.argument_completion = None;
            self.argument_dismissed = None;
            return;
        };
        if self.argument_dismissed.as_deref() == Some(content.as_str()) {
            self.argument_completion = None;
            return;
        }
        if self.argument_dismissed.is_some() {
            self.argument_dismissed = None;
        }
        if self.model_choices.is_empty() {
            self.argument_completion = None;
            self.request_models(ModelRequest::Cache);
            return;
        }
        let provider = self.worker.provider_name();
        match argument {
            ModelArgument::Model { query } => {
                let key = format!("models:{query}");
                let same = self.argument_completion.as_ref().is_some_and(|completion| {
                    completion.kind == ArgumentKind::Models && completion.key == key
                });
                if !same {
                    let entries = self
                        .model_choices
                        .iter()
                        .map(|choice| {
                            let summary = choice
                                .effort
                                .as_ref()
                                .map(|effort| format!("effort: {effort}"))
                                .unwrap_or_default();
                            PopupEntry::new(choice.id.clone()).with_summary(summary)
                        })
                        .collect();
                    let mut popup = Popup::new(self.theme, entries);
                    popup.set_placement(PopupPlacement::Above);
                    popup.set_max_rows(8);
                    popup.set_ranked_filter(move |entry, query| {
                        model_match_score(query, &entry.label, &provider)
                    });
                    self.argument_completion = Some(ArgumentCompletion {
                        popup,
                        kind: ArgumentKind::Models,
                        key,
                        model: None,
                    });
                }
                let current_model = self.model.clone();
                if let Some(completion) = self.argument_completion.as_mut() {
                    completion.popup.set_query(query.clone());
                    if !same {
                        if query.is_empty() {
                            let index = completion
                                .popup
                                .visible_items()
                                .position(|entry| entry.label == current_model);
                            match index {
                                Some(index) => completion.popup.set_selected(index),
                                None => completion.popup.select_first(),
                            }
                        } else {
                            completion.popup.select_first();
                        }
                    }
                    completion.popup.open();
                }
            }
            ModelArgument::Effort { query, effort } => {
                let Some(choice) =
                    best_model_match(&self.model_choices, &query, &provider).cloned()
                else {
                    self.argument_completion = None;
                    return;
                };
                if choice.efforts.is_empty() {
                    self.argument_completion = None;
                    return;
                }
                let key = format!("efforts:{}:{effort}", choice.id);
                let same = self.argument_completion.as_ref().is_some_and(|completion| {
                    completion.kind == ArgumentKind::Efforts && completion.key == key
                });
                if !same {
                    let current = choice.effort.clone();
                    let default = choice.default_effort.clone();
                    let entries = choice
                        .efforts
                        .iter()
                        .map(|level| {
                            let summary = if Some(level) == current.as_ref() {
                                "current".to_string()
                            } else if Some(level.as_str()) == default.as_deref() {
                                "default".to_string()
                            } else {
                                String::new()
                            };
                            PopupEntry::new(level.clone()).with_summary(summary)
                        })
                        .collect();
                    let mut popup = Popup::new(self.theme, entries);
                    popup.set_placement(PopupPlacement::Above);
                    popup.set_max_rows(8);
                    let current = choice
                        .efforts
                        .iter()
                        .position(|level| Some(level) == current.as_ref());
                    popup.set_current(current);
                    self.argument_completion = Some(ArgumentCompletion {
                        popup,
                        kind: ArgumentKind::Efforts,
                        key,
                        model: Some(choice.id.clone()),
                    });
                }
                let effective = choice
                    .effort
                    .clone()
                    .or_else(|| choice.default_effort.clone());
                if let Some(completion) = self.argument_completion.as_mut() {
                    completion.popup.set_query(effort.clone());
                    if !same {
                        let index = effective.and_then(|level| {
                            completion
                                .popup
                                .visible_items()
                                .position(|entry| entry.label == level)
                        });
                        match index {
                            Some(index) => completion.popup.set_selected(index),
                            None => completion.popup.select_first(),
                        }
                    }
                    completion.popup.open();
                }
            }
        }
    }

    fn handle_argument_completion_key(&mut self, input: Input) -> bool {
        let Some(mut completion) = self.argument_completion.take() else {
            return false;
        };
        if !completion.popup.is_open() {
            self.argument_completion = Some(completion);
            return false;
        }
        match input {
            Input::Up
            | Input::Down
            | Input::PageUp
            | Input::PageDown
            | Input::Home
            | Input::End => {
                completion.popup.handle_input(input);
                self.argument_completion = Some(completion);
                true
            }
            Input::Tab => {
                let Some(label) = completion
                    .popup
                    .selected_item()
                    .map(|entry| entry.label.clone())
                else {
                    self.argument_completion = Some(completion);
                    return false;
                };
                let text = match completion.kind {
                    ArgumentKind::Models => format!("/model {label} "),
                    ArgumentKind::Efforts => {
                        let model = parse_model_argument(&self.input.content())
                            .and_then(|argument| match argument {
                                ModelArgument::Effort { query, .. } => Some(query),
                                ModelArgument::Model { .. } => None,
                            })
                            .unwrap_or_default();
                        format!("/model {model} {label}")
                    }
                };
                let _ = self.input_state.set_text(&mut self.input, &text);
                self.argument_completion = None;
                self.sync_command_popup();
                self.refresh_input_color();
                self.sync_composer_snapshot();
                true
            }
            Input::Enter => {
                let accepted =
                    matches!(completion.popup.handle_input(input), PopupAction::Accept(_));
                if accepted
                    && let Some(label) = completion
                        .popup
                        .selected_item()
                        .map(|entry| entry.label.clone())
                {
                    match completion.kind {
                        ArgumentKind::Models => self.apply_model_query(&label, None),
                        ArgumentKind::Efforts => {
                            let model = completion.model.clone().unwrap_or_default();
                            self.apply_model_and_effort(model, Some(label));
                        }
                    }
                    self.argument_completion = None;
                    self.input.set_content("", Position::new(0, 0));
                    self.input_state.clear_undo();
                    self.sync_command_popup();
                    self.refresh_input_color();
                    self.sync_composer_snapshot();
                    return true;
                }
                self.argument_completion = Some(completion);
                false
            }
            Input::Esc => {
                completion.popup.handle_input(input);
                self.argument_dismissed = Some(self.input.content());
                self.argument_completion = None;
                true
            }
            _ => {
                self.argument_completion = Some(completion);
                false
            }
        }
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
        self.enter_chat();
        self.messages
            .push(UiMessage::plain(Role::User, text.clone()));
        self.selection.cancel();
        self.scroll.scroll_to_bottom();
        self.busy = true;
        self.spinner_started = std::time::Instant::now();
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
            // Scheme `display`, `write` and `newline` are captured into
            // `output` instead of being written to the terminal, where they
            // would corrupt the ratatui frame. Show them as part of the system
            // note, before the result marker.
            let mut text = result.output.trim_end_matches('\n').to_string();
            let status = if result.ok {
                if result.repr.is_empty() {
                    String::new()
                } else {
                    format!("=> {}", result.repr)
                }
            } else {
                format!("!! {}", result.error.unwrap_or_default())
            };
            if !status.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&status);
            }
            if text.is_empty() {
                text = "=> ".to_string();
            }
            let _ = tx.send(text);
        });
        self.enter_chat();
        self.messages.push(UiMessage::plain(Role::System, shown));
    }

    /// Run a shell command through the `bash` tool. The panel is pushed before
    /// the command starts so the transcript shows what is running, and the
    /// `ShellOutcome` fills its body in place. This is not a model tool call,
    /// so it never becomes a `TurnActivity`.
    fn shell(&mut self, command: String) {
        if command.is_empty() {
            return;
        }
        let block = self.push_shell_block(command.clone());
        self.follow_if_following();
        self.shell_running = true;
        // The status row is one line too; name the command's first line.
        let summary = command.lines().next().unwrap_or_default();
        self.activity = format!("running {summary}");
        let worker = self.worker.clone();
        let tx = self.shell_tx.clone();
        tokio::spawn(async move {
            let result = worker.run_shell(&command).await;
            let _ = tx.send(ShellOutcome { block, result });
        });
    }

    fn on_shell_done(&mut self, outcome: ShellOutcome) {
        // The exit status JSON is noise here; a failure already says
        // "exit status N" in the output. Clip it like activity details so one
        // chatty command cannot dominate the transcript.
        let output = clip_details(&outcome.result.content);
        if let Some(block) = self.shell_blocks.borrow_mut().get_mut(&outcome.block) {
            block.finish(output, outcome.result.is_error);
        }
        self.shell_running = false;
        if !self.busy {
            self.activity = "ready".to_string();
        }
        self.follow_if_following();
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
                let worker = self.worker.clone();
                let tx = self.repl_tx.clone();
                let name = name.to_string();
                let rest = rest.to_string();
                tokio::spawn(async move {
                    let text = match scheme.run_command(&name, &rest).await {
                        Some(Ok(text)) => format!("=> {text}"),
                        Some(Err(error)) => format!("!! {error}"),
                        None => format!("no such command: {name}"),
                    };
                    // `(history/append! ...)` from a command is visible on this
                    // frame, not after the next sampler tick.
                    worker.flush_history();
                    let _ = tx.send(text);
                });
                return;
            }
        }
        match name {
            "quit" | "q" => self.should_quit = true,
            "help" => self.note(
                "/help /quit /clear /model [QUERY] [EFFORT] /effort [LEVEL] /agent [NAME] /provider NAME /abort /tools /skills /session /recap /parent\n\
                 /model with no query opens the picker; /model haiku applies the best match; /model haiku high sets both\n\
                 /agent with no name opens the agent picker; /agent Plan selects an agent label\n\
                 /parent returns to the previous session (Alt+Left does the same)\n\
                 /image PATH previews a local image inline in Ghostty\n\
                 ,expr evaluates Scheme in the worker; ,@expr targets the worker explicitly\n\
                 ! at an empty composer enters shell mode; Enter runs the command in the focused project root\n\
                 Down at the visual end of the composer opens the subagent overview",
            ),
            "clear" => {
                self.messages = MessageList::new(self.theme);
                self.activities.borrow_mut().clear();
                self.markdown_masks.borrow_mut().clear();
                self.markdown_images.borrow_mut().clear();
                self.image_viewer = None;
                self.activity_areas.borrow_mut().clear();
                self.shell_blocks.borrow_mut().clear();
                self.history_blocks.borrow_mut().clear();
                self.replayed_assistants.clear();
                self.current_activity = None;
                self.turn_prose = false;
                self.thought_text.clear();
                self.thought_started = None;
                self.thought_block = None;
                self.tool_items.clear();
                self.assistant_index = None;
                self.assistant_text.clear();
                self.assistant_dirty = false;
                self.selection.cancel();
                self.sync_scene();
            }
            "model" if rest.is_empty() => self.open_model_picker(),
            "model" => {
                let (query, effort) = match rest.split_once(char::is_whitespace) {
                    Some((model, effort)) => {
                        let effort = effort.trim();
                        (
                            model.trim().to_string(),
                            (!effort.is_empty()).then(|| effort.to_string()),
                        )
                    }
                    None => (rest.to_string(), None),
                };
                self.queue_model_apply(query, effort);
            }
            "effort" if rest.is_empty() => self.open_effort_picker(),
            "effort" => self.accept_effort(rest.to_string()),
            "agent" if rest.is_empty() => self.open_agent_picker(),
            "agent" => self.accept_agent(rest.to_string()),
            "provider" if !rest.is_empty() => match self.worker.select_provider(rest) {
                Ok(selection) => {
                    self.model = selection.model.clone();
                    self.effort = selection
                        .effort
                        .clone()
                        .or_else(|| self.worker.effort());
                    self.model_choices.clear();
                    self.request_models(ModelRequest::Cache);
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
                let tools = self.worker.tools();
                let mut lines = vec![format!("tools: {}", tools.names().join(", "))];
                for (name, problem) in tools.invalid_tools() {
                    lines.push(format!("!! {name}: invalid schema at {problem}"));
                }
                self.note(lines.join("\n"));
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
                let view = self.worker.session_view();
                let parent = view
                    .parent_id
                    .as_deref()
                    .map(|parent| format!(" parent {parent}"))
                    .unwrap_or_default();
                self.note(format!(
                    "session {} at {}{}",
                    self.session_id,
                    self.worker
                        .session_file()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "unknown".to_string()),
                    parent
                ));
            }
            "parent" => self.return_to_parent(),
            "image" => self.push_image_preview(rest),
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
        self.enter_chat();
        self.messages
            .push(UiMessage::plain(Role::System, text.into()));
        self.follow_if_following();
    }

    /// Keep the transcript pinned to the bottom only while the user is
    /// following it. PgUp pauses follow mode, so streaming must not drag the
    /// viewport back down.
    fn follow_if_following(&mut self) {
        if self.scroll.is_following() {
            self.scroll.scroll_to_bottom();
        }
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
                self.spinner_started = std::time::Instant::now();
                self.activity = "thinking".to_string();
            }
            AgentEvent::TurnStart { .. } => {
                self.turn_prose = false;
                self.activity = "thinking".to_string();
                self.assistant_index = None;
                self.assistant_text.clear();
                self.assistant_dirty = false;
                self.thought_text.clear();
                self.thought_started = None;
                self.thought_block = None;
            }
            AgentEvent::MessageStart { .. } => {}
            AgentEvent::MessageUpdate { update, .. } => self.on_update(update),
            AgentEvent::MessageEnd { message } => {
                if message.role == intron_core::message::Role::Assistant {
                    // Only prose belongs in the transcript. Reasoning is an
                    // activity item, collapsed into the turn summary.
                    let text = message.answer_text();
                    if !text.is_empty() {
                        self.assistant_text = text;
                    }
                    self.assistant_dirty = false;
                    if !self.assistant_text.is_empty() {
                        self.set_assistant_text_from_current();
                    }
                    // Providers usually stream reasoning deltas, but a
                    // message-end alone still carries the thinking. Do not lose
                    // it from the turn summary.
                    if self.thought_text.trim().is_empty()
                        && let Some(thinking) = message.content.iter().find_map(|block| match block
                        {
                            intron_core::message::ContentBlock::Thinking { thinking } => {
                                Some(thinking.clone())
                            }
                            _ => None,
                        })
                    {
                        self.thought_text = thinking;
                    }
                    self.finish_thought();
                    if let Some(usage) = message.usage {
                        self.context_tokens = usage.input.saturating_add(usage.output);
                    }
                }
                self.follow_if_following();
            }
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                name,
                arguments,
            } => {
                let kind = activity_kind(&name);
                let title = activity_title(&name, &arguments);
                let (block, item) = if let Some(pair) = self.tool_items.get(&tool_call_id).copied()
                {
                    pair
                } else {
                    let block = self.ensure_activity();
                    let item = self.push_activity_item(
                        block,
                        ActivityItem::new(kind.clone(), title.clone())
                            .with_status(ActivityStatus::Running),
                    );
                    self.tool_items.insert(tool_call_id.clone(), (block, item));
                    (block, item)
                };
                self.update_activity_item(block, item, |item| {
                    item.kind = kind;
                    item.title = title;
                    item.status = ActivityStatus::Running;
                });
                self.activity = format!("running {name}");
                self.follow_if_following();
            }
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                name,
                result,
                duration_ms,
            } => {
                let (block, item) = if let Some(pair) = self.tool_items.remove(&tool_call_id) {
                    pair
                } else {
                    let block = self.ensure_activity();
                    let item = self.push_activity_item(
                        block,
                        ActivityItem::new(activity_kind(&name), name.clone()),
                    );
                    (block, item)
                };
                let status = if result.is_error {
                    ActivityStatus::Error
                } else {
                    ActivityStatus::Done
                };
                let details = tool_details(&result);
                let duration = Duration::from_millis(duration_ms);
                self.update_activity_item(block, item, |item| {
                    item.details = details;
                    item.duration = Some(duration);
                    item.status = status;
                });
                self.follow_if_following();
            }
            AgentEvent::TurnEnd { .. } => {
                self.finish_activity(ActivityStatus::Done);
            }
            AgentEvent::RunEnd { reason, .. } => {
                self.busy = false;
                let status = if reason == "done" || reason == "aborted" {
                    ActivityStatus::Done
                } else {
                    ActivityStatus::Error
                };
                self.finish_activity(status);
                self.current_activity = None;
                // A normal finish is idle, not a status line. A failed or
                // aborted run keeps only the short reason in the row; the
                // transcript note carries the detail. The turn count belongs
                // to the agent, not the status widget.
                if reason == "done" {
                    self.activity.clear();
                } else {
                    self.activity = reason.clone();
                }
                if reason != "done" {
                    self.note(format!("run ended: {reason}"));
                }
            }
            AgentEvent::LimitReached { message, hint, .. } => {
                self.busy = false;
                self.finish_activity(ActivityStatus::Error);
                self.current_activity = None;
                self.note(format!("{message}; {hint}"));
            }
            AgentEvent::AgentEnd => {
                self.busy = false;
                self.finish_activity(ActivityStatus::Done);
                self.current_activity = None;
            }
            AgentEvent::Error { message } => {
                self.busy = false;
                self.finish_activity(ActivityStatus::Error);
                self.current_activity = None;
                self.note(format!("error: {message}"));
            }
            AgentEvent::History { entry_id, history } => {
                self.push_history(&entry_id, history);
            }
            AgentEvent::Subagent {
                session_id,
                parent_session_id,
                description,
                state,
            } => {
                // A child runs beside the parent transcript. Show one compact
                // line and leave `busy` to the parent's own runs; a background
                // result starts an ordinary parent response. A replayed event
                // for the same state is not a second transition.
                //
                // Only the current session's direct children belong in this
                // view. A root child that finishes while another child is
                // attached is recorded in the root and answered on return, not
                // shown in the attached child's transcript.
                if parent_session_id == self.session_id {
                    let event_state = state;
                    let state = SubagentState::from_event_state(&event_state);
                    self.subagent_panel.note_terminal(
                        &session_id,
                        &parent_session_id,
                        &description,
                        state,
                        Instant::now(),
                    );
                    if self.subagent_panel.is_open() {
                        self.refresh_subagent_rows(true);
                    }
                    if let Some(note) =
                        self.subagent_notes
                            .note(&session_id, &description, &event_state)
                    {
                        self.note(note);
                    }
                }
            }
        }
    }

    fn on_update(&mut self, update: MessageUpdate) {
        match update {
            MessageUpdate::Delta { text } => {
                if !self.turn_prose {
                    self.turn_prose = true;
                    // New prose starts a new phase. Any activity that already
                    // exists was created before this answer (a thought item or
                    // a previous tool-only phase), so close it and let the next
                    // thought or tool open a summary below the prose.
                    self.current_activity = None;
                }
                if self.assistant_index.is_none() {
                    self.start_assistant();
                }
                self.assistant_text.push_str(&text);
                // Re-parsing the whole reply per token is quadratic. Let the
                // event loop rebuild it once, after the batch, before drawing.
                self.assistant_dirty = true;
                self.follow_if_following();
            }
            MessageUpdate::ThinkingDelta { text } => {
                if self.thought_started.is_none() {
                    self.thought_started = Some(std::time::Instant::now());
                }
                // Reserve the activity when reasoning starts. The answer block
                // is created lazily on its first delta, so a reasoning-then-
                // answer turn keeps the thought above the answer instead of
                // trailing a one-item summary below it.
                if self.thought_block.is_none() {
                    self.thought_block = Some(self.ensure_activity());
                }
                // Defer the item until message end so its details and duration
                // are complete. The reserved block decides where it lands.
                if self.thought_text.len() < ACTIVITY_DETAILS_BYTES {
                    let room = ACTIVITY_DETAILS_BYTES.saturating_sub(self.thought_text.len());
                    self.thought_text.extend(text.chars().take(room));
                }
                self.activity = "thinking".to_string();
            }
            MessageUpdate::ToolCallStart { id, name } => {
                if !self.tool_items.contains_key(&id) {
                    let block = self.ensure_activity();
                    let item = self.push_activity_item(
                        block,
                        ActivityItem::new(activity_kind(&name), name.clone())
                            .with_status(ActivityStatus::Running),
                    );
                    self.tool_items.insert(id, (block, item));
                }
                self.activity = format!("calling {name}");
            }
            MessageUpdate::ToolCallDelta { .. } => {}
            MessageUpdate::ToolCallEnd { .. } => {}
            MessageUpdate::Usage { usage } => {
                self.context_tokens = usage.input.saturating_add(usage.output);
            }
            MessageUpdate::StopReason { .. } | MessageUpdate::Unknown { .. } => {}
        }
    }

    /// Push a shell-output placeholder into the block order and create its
    /// compact panel.
    fn push_shell_block(&mut self, command: String) -> usize {
        self.enter_chat();
        self.messages
            .push(UiMessage::plain(Role::System, String::new()));
        let index = self.messages.len().saturating_sub(1);
        self.shell_blocks
            .borrow_mut()
            .insert(index, ShellBlock::new(command));
        index
    }

    /// Push an activity placeholder into the block order and create its widget.
    ///
    /// The transcript renders the placeholder index as the `TurnActivity`, so
    /// prose, activity and the next prose stay in one scrollable sequence.
    fn push_activity(&mut self) -> usize {
        self.enter_chat();
        self.messages
            .push(UiMessage::plain(Role::System, String::new()));
        let index = self.messages.len().saturating_sub(1);
        self.activities
            .borrow_mut()
            .insert(index, TurnActivity::new(self.theme));
        index
    }

    /// The activity for the current phase, created on its first thought or
    /// tool call. It is reused across tool-only turns so a long tool loop
    /// reads as one summary.
    fn ensure_activity(&mut self) -> usize {
        if let Some(index) = self.current_activity {
            return index;
        }
        let index = self.push_activity();
        self.current_activity = Some(index);
        index
    }

    fn push_activity_item(&mut self, block: usize, item: ActivityItem) -> usize {
        let mut activities = self.activities.borrow_mut();
        let Some(activity) = activities.get_mut(&block) else {
            return 0;
        };
        activity.push(item);
        activity.items().len().saturating_sub(1)
    }

    fn update_activity_item(
        &mut self,
        block: usize,
        item: usize,
        update: impl FnOnce(&mut ActivityItem),
    ) {
        let mut activities = self.activities.borrow_mut();
        let Some(activity) = activities.get_mut(&block) else {
            return;
        };
        let mut items = activity.items().to_vec();
        if let Some(target) = items.get_mut(item) {
            update(target);
            activity.set_items(items);
        }
    }

    /// Mark whatever is still running in the current turn as finished.
    fn finish_activity(&mut self, status: ActivityStatus) {
        if let Some(block) = self.current_activity {
            let mut activities = self.activities.borrow_mut();
            if let Some(activity) = activities.get_mut(&block) {
                let mut items = activity.items().to_vec();
                for item in &mut items {
                    if item.status == ActivityStatus::Running {
                        item.status = status;
                    }
                }
                activity.set_items(items);
            }
        }
        self.thought_text.clear();
        self.thought_started = None;
        self.thought_block = None;
    }

    /// Attach this message's streamed reasoning to the phase it began in.
    ///
    /// The block was reserved on the first reasoning delta, before any answer
    /// prose, so the thought stays above the answer. Without a reserved block
    /// (a message-end-only thought), create the current phase now.
    fn finish_thought(&mut self) {
        let block = self.thought_block.take();
        let details = std::mem::take(&mut self.thought_text);
        if details.trim().is_empty() {
            return;
        }
        let block = block.unwrap_or_else(|| self.ensure_activity());
        let title = thought_title(&details);
        let details = clip_details(&details);
        let duration = self
            .thought_started
            .take()
            .map(|start| start.elapsed())
            .unwrap_or_default();
        self.push_activity_item(
            block,
            ActivityItem::new(ActivityKind::Thought, title)
                .with_details(details)
                .with_duration(duration)
                .with_status(ActivityStatus::Done),
        );
    }

    fn start_assistant(&mut self) {
        if self.assistant_index.is_some() {
            return;
        }
        self.enter_chat();
        self.assistant_text.clear();
        self.messages
            .push(UiMessage::plain(Role::Assistant, String::new()));
        self.assistant_index = Some(self.messages.len().saturating_sub(1));
    }

    /// Rebuild the streaming assistant block once, after a batch of deltas.
    fn flush_assistant_stream(&mut self) {
        if !self.assistant_dirty {
            return;
        }
        self.assistant_dirty = false;
        self.set_assistant_text_from_current();
    }

    fn set_assistant_text_from_current(&mut self) {
        // Move the buffer out to avoid cloning a potentially long reply while
        // the message block is borrowed mutably.
        let text = std::mem::take(&mut self.assistant_text);
        self.set_assistant_text(&text);
        self.assistant_text = text;
    }

    fn set_assistant_text(&mut self, text: &str) {
        if self.assistant_index.is_none() {
            self.start_assistant();
        }
        let Some(index) = self.assistant_index else {
            return;
        };
        let width = self.assistant_width.max(1);
        self.layout_markdown_block(index, text, width);
    }

    /// Lay out one Markdown message into its block, resolving image previews
    /// against the focused project root. Shared by streaming prose, replayed
    /// replies and `/image`.
    fn layout_markdown_block(&mut self, index: usize, text: &str, width: u16) {
        let base_dir = self.worker.focus_root();
        let width = width.max(1);
        let output = {
            let mut images = self.images.borrow_mut();
            if images.is_enabled() {
                markdown_text_with_images(
                    &display_text(text),
                    self.palette,
                    width,
                    self.table_style,
                    &mut images,
                    &base_dir,
                )
            } else {
                markdown_text(&display_text(text), self.palette, width, self.table_style)
            }
        };
        if let Some(ContentBlock::Message { content, .. }) = self.messages.block_mut(index) {
            *content = output.text;
        }
        self.markdown_masks.borrow_mut().insert(index, output.mask);
        self.markdown_images
            .borrow_mut()
            .insert(index, output.images);
    }

    /// Re-lay out the assistant block when the content width changes. The
    /// assistant text still lives in `assistant_text`, so a table follows the
    /// terminal instead of being clipped to the width it streamed in at.
    fn ensure_assistant_layout(&mut self, width: u16) {
        let width = width.max(1);
        if self.assistant_width == width {
            return;
        }
        self.assistant_width = width;
        if self.assistant_index.is_some() && !self.assistant_text.is_empty() {
            self.set_assistant_text_from_current();
        }
        // Replayed replies use the same Markdown renderer as a live one. They
        // were pushed before the first draw, when the content width was still
        // unknown; lay them out now and again on a resize.
        let replayed = self.replayed_assistants.clone();
        for (index, text) in replayed {
            self.layout_markdown_block(index, &text, width);
        }
    }

    /// Write queued Kitty graphics escape sequences before the frame paints
    /// the placeholder cells that reference them.
    fn flush_image_transmissions(&self) -> io::Result<()> {
        let pending = self.images.borrow_mut().take_pending();
        if pending.is_empty() {
            return Ok(());
        }
        let mut out = io::stdout().lock();
        for sequence in pending {
            out.write_all(&sequence)?;
        }
        out.flush()
    }

    /// `/image PATH` appends a preview block to the UI transcript. It is not
    /// sent to the model and not persisted in the session file, like a shell
    /// line or a Scheme note.
    fn push_image_preview(&mut self, argument: &str) {
        let argument = argument
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'')
            .trim();
        if argument.is_empty() {
            self.note("/image PATH, e.g. /image docs/screenshot-chat.png");
            return;
        }
        let base_dir = self.worker.focus_root();
        let Some(path) = image_preview::resolve_image_target(argument, &base_dir) else {
            self.note(format!("not a local image path: {argument}"));
            return;
        };
        let alt = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(argument);
        self.push_image_preview_at(&path, alt);
    }

    fn push_image_preview_at(&mut self, path: &Path, alt: &str) {
        if !self.images.borrow().is_enabled() {
            self.note(format!(
                "image preview needs Ghostty or another Kitty graphics terminal; cannot show {}",
                path.display()
            ));
            return;
        }
        let alt = alt.replace(['[', ']'], " ");
        let target = path.display().to_string().replace('>', "%3E");
        let markdown = format!("![{alt}](<{target}>)");
        self.enter_chat();
        self.messages
            .push(UiMessage::plain(Role::Assistant, String::new()));
        let index = self.messages.len().saturating_sub(1);
        self.replayed_assistants.push((index, markdown.clone()));
        let width = self.assistant_width.max(1);
        self.layout_markdown_block(index, &markdown, width);
        self.follow_if_following();
    }

    /// Drain `(image/preview! ...)` calls queued by Scheme. Called on every
    /// event-loop wake, like composer actions.
    fn flush_scheme_image_previews(&mut self) -> bool {
        let paths = self.worker.scheme().host.take_image_previews();
        if paths.is_empty() {
            return false;
        }
        for path in paths {
            self.push_image_preview(&path);
        }
        true
    }

    /// Save a clipboard image under the state images directory and show it.
    fn apply_pasted_image(&mut self, image: Option<ClipboardImage>) {
        let Some(image) = image else {
            self.note("clipboard has no image (copy an image, then press ^V)");
            return;
        };
        if !self.images.borrow().is_enabled() {
            self.note(
                "image preview needs Ghostty or another Kitty graphics terminal; cannot show pasted image",
            );
            return;
        }
        let dir = intron_core::config::images_dir();
        match save_rgba_png(
            &dir,
            u32::try_from(image.width).unwrap_or(0),
            u32::try_from(image.height).unwrap_or(0),
            &image.rgba,
        ) {
            Ok(path) => self.push_image_preview_at(&path, "pasted image"),
            Err(reason) => self.note(format!("could not save pasted image: {reason}")),
        }
    }

    fn request_image_paste(&self) {
        let backend = Arc::clone(&self.clipboard);
        let tx = self.clipboard_image_tx.clone();
        tokio::task::spawn_blocking(move || {
            let image = backend.paste_image();
            let _ = tx.send(image);
        });
    }

    fn open_image_at(&mut self, column: u16, row: u16) -> bool {
        let image = self
            .transcript_snapshot
            .borrow()
            .image_at(column, row)
            .cloned();
        let Some(image) = image else {
            return false;
        };
        self.image_viewer = Some(ImageViewer {
            path: image.path,
            alt: image.alt,
        });
        true
    }

    fn prepare_image_viewer(&mut self, screen: Size) -> Option<PreparedViewer> {
        let viewer = self.image_viewer.as_ref()?.clone();
        if !self.images.borrow().is_enabled() {
            return Some(PreparedViewer {
                alt: viewer.alt,
                render: Err(
                    "image preview needs Ghostty or another Kitty graphics terminal".to_string(),
                ),
            });
        }
        let max_cols = screen.width.saturating_sub(4).clamp(1, MAX_IMAGE_COLS);
        let max_rows = screen.height.saturating_sub(5).clamp(1, MAX_PREVIEW_ROWS);
        let target = viewer.path.to_string_lossy();
        let outcome =
            self.images
                .borrow_mut()
                .render_target(&target, Path::new("."), max_cols, max_rows);
        let render = match outcome {
            ImageOutcome::Rendered(render) => Ok(render),
            ImageOutcome::Failed(reason) => Err(reason),
            ImageOutcome::Unsupported | ImageOutcome::Ignored => {
                Err(format!("cannot preview {}", viewer.path.display()))
            }
        };
        Some(PreparedViewer {
            alt: viewer.alt,
            render,
        })
    }

    fn render_image_viewer(&self, screen: Rect, buf: &mut Buffer, viewer: &PreparedViewer) {
        if screen.width == 0 || screen.height == 0 {
            return;
        }
        let hint = if viewer.alt.is_empty() {
            "Click or Esc to close".to_string()
        } else {
            format!("{} · click or Esc to close", viewer.alt)
        };
        let hint_width = u16::try_from(hint.chars().count()).unwrap_or(u16::MAX);
        let (panel_width, panel_height) = match &viewer.render {
            Ok(render) => (
                render
                    .cols
                    .saturating_add(2)
                    .max(hint_width.saturating_add(2))
                    .min(screen.width)
                    .max(1),
                render.rows.saturating_add(3).min(screen.height).max(1),
            ),
            Err(_) => (
                screen
                    .width
                    .saturating_sub(4)
                    .clamp(4, 60)
                    .min(screen.width),
                screen
                    .height
                    .saturating_sub(4)
                    .clamp(3, 6)
                    .min(screen.height),
            ),
        };
        let panel = Rect {
            x: screen.x + screen.width.saturating_sub(panel_width) / 2,
            y: screen.y + screen.height.saturating_sub(panel_height) / 2,
            width: panel_width,
            height: panel_height,
        };
        Clear.render(panel, buf);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.theme.border))
            .style(Style::default().bg(self.theme.element_bg));
        let inner = block.inner(panel);
        block.render(panel, buf);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        match &viewer.render {
            Ok(render) => {
                let image_height = inner.height.saturating_sub(1);
                let image_width = inner.width.min(render.cols);
                let image_x = inner.x + inner.width.saturating_sub(image_width) / 2;
                if image_height > 0 {
                    Paragraph::new(Text::from(render.placeholder_lines())).render(
                        Rect {
                            x: image_x,
                            y: inner.y,
                            width: image_width,
                            height: image_height.min(render.rows),
                        },
                        buf,
                    );
                }
                Paragraph::new(Line::from(Span::styled(
                    truncate_width(&hint, inner.width as usize),
                    Style::default()
                        .fg(self.theme.text_muted)
                        .bg(self.theme.element_bg),
                )))
                .alignment(Alignment::Center)
                .render(
                    Rect {
                        x: inner.x,
                        y: inner.y + inner.height.saturating_sub(1),
                        width: inner.width,
                        height: 1,
                    },
                    buf,
                );
            }
            Err(reason) => {
                Paragraph::new(Line::from(Span::styled(
                    format!("Cannot preview image: {reason}"),
                    Style::default()
                        .fg(self.theme.error)
                        .bg(self.theme.element_bg),
                )))
                .style(Style::default().bg(self.theme.element_bg))
                .wrap(Wrap { trim: false })
                .render(inner, buf);
            }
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
        CommandSpec::new("model", "Choose a model, or /model QUERY [EFFORT]"),
        CommandSpec::new("effort", "Set reasoning effort: /effort LEVEL"),
        CommandSpec::new("agent", "Choose the active agent, or /agent NAME"),
        CommandSpec::new("provider", "Switch provider: /provider NAME"),
        CommandSpec::new("abort", "Abort the running turn"),
        CommandSpec::new("tools", "List registered tools"),
        CommandSpec::new("skills", "List available skills"),
        CommandSpec::new("session", "Show the current session"),
        CommandSpec::new("parent", "Return to the parent session"),
        CommandSpec::new("image", "Preview a local image inline: /image PATH"),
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

/// What the command palette did with a key.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CommandPopupResponse {
    Ignored,
    Consumed,
    /// The completion was inserted and Enter should run it immediately.
    Submit(String),
}

/// Handle a key while the command palette is visible.
///
/// Navigation keys are consumed by the popup. Tab accepts the selected command
/// into `input` without submitting it; Enter accepts it and asks the app to run
/// it. Esc dismisses the palette while keeping the input. Everything else
/// returns [`CommandPopupResponse::Ignored`] so typing and editing still reach
/// the text field.
fn handle_command_popup_input(
    input: &mut TextField,
    state: &mut TextInputState,
    popup: &mut CommandPopup,
    key: Input,
) -> CommandPopupResponse {
    if !popup.is_visible() {
        return CommandPopupResponse::Ignored;
    }
    match key {
        Input::Up | Input::Down | Input::PageUp | Input::PageDown | Input::Home | Input::End => {
            popup.handle_input(key);
            CommandPopupResponse::Consumed
        }
        Input::Tab | Input::Enter => {
            if !matches!(popup.handle_input(key), PopupAction::Accept(_)) {
                return CommandPopupResponse::Ignored;
            }
            let Some(completion) = popup.completion() else {
                return CommandPopupResponse::Ignored;
            };
            let text = match &completion {
                CommandCompletion::Insert(text) => text.clone(),
            };
            apply_command_completion(input, state, popup, completion);
            if key == Input::Enter {
                CommandPopupResponse::Submit(text)
            } else {
                CommandPopupResponse::Consumed
            }
        }
        Input::Esc => {
            popup.handle_input(key);
            CommandPopupResponse::Consumed
        }
        _ => CommandPopupResponse::Ignored,
    }
}

fn apply_command_completion(
    input: &mut TextField,
    state: &mut TextInputState,
    popup: &mut CommandPopup,
    completion: CommandCompletion,
) {
    match completion {
        CommandCompletion::Insert(text) => {
            let _ = state.set_text(input, &text);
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
        .map(|model| {
            let summary = model
                .effort
                .map(|effort| format!("effort: {effort}"))
                .unwrap_or_default();
            PopupEntry::new(model.id).with_summary(summary)
        })
        .collect();
    let mut picker = Popup::new(theme, entries);
    picker.set_placement(PopupPlacement::Above);
    picker.set_max_rows(8);
    picker.set_current(current);
    if let Some(current) = current {
        picker.set_selected(current);
    }
    picker.open();
    picker
}

/// A `/model` argument: either a model query, or a resolved model query plus
/// the effort slot after it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ModelArgument {
    Model { query: String },
    Effort { query: String, effort: String },
}

/// Parse `/model ...` argument text. A bare `/model` is a command trigger and
/// returns `None`; `/model ` (with the space) is an empty model query. The
/// effort slot exists as soon as whitespace follows the model token, so
/// `/model haiku ` lists levels and `/model haiku high` prefilters them.
fn parse_model_argument(input: &str) -> Option<ModelArgument> {
    let rest = input.strip_prefix("/model")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    match rest.split_once(char::is_whitespace) {
        Some((model, effort)) => Some(ModelArgument::Effort {
            query: model.to_string(),
            effort: effort.trim_start().to_string(),
        }),
        None => Some(ModelArgument::Model {
            query: rest.to_string(),
        }),
    }
}

/// The transcript note for a model application, naming the effort when the
/// model advertises one.
fn model_note(selection: &intron_core::selection::ModelSelection) -> String {
    match selection.effort.as_deref() {
        Some(effort) => format!(
            "model = {} (provider {}, effort {})",
            selection.model, selection.provider, effort
        ),
        None => format!(
            "model = {} (provider {})",
            selection.model, selection.provider
        ),
    }
}

/// The model id the picker would hand to `Worker::select_model`.
fn model_selection_target(picker: &Popup<PopupEntry>) -> Option<String> {
    picker.selected_item().map(|entry| entry.label.clone())
}

/// The most details one expanded activity item carries. The collapsed summary
/// only needs a title; expansion is for the output the user asked to inspect.
const ACTIVITY_DETAILS_BYTES: usize = 16 * 1024;
/// The most lines of details one expanded activity item carries.
const ACTIVITY_DETAIL_LINES: usize = 80;

fn activity_kind(name: &str) -> ActivityKind {
    match name {
        "bash" | "shell" => ActivityKind::Command,
        "edit" | "write" | "apply_patch" => ActivityKind::Edit,
        "read" | "grep" | "glob" | "list" | "ls" => ActivityKind::Read,
        _ => ActivityKind::Tool,
    }
}

fn activity_title(name: &str, arguments: &serde_json::Value) -> String {
    let key = match name {
        "bash" | "shell" => "command",
        "read" | "edit" | "write" => "path",
        _ => "",
    };
    let value = arguments
        .get(key)
        .and_then(|value| value.as_str())
        .unwrap_or(name);
    let line = value.lines().next().unwrap_or(value);
    truncate_width(line.trim(), 80)
}

fn clip_details(text: &str) -> String {
    let mut out = String::new();
    let mut shown = 0usize;
    for line in text.lines() {
        if shown >= ACTIVITY_DETAIL_LINES || out.len() >= ACTIVITY_DETAILS_BYTES {
            break;
        }
        let clipped: String = line.chars().take(2000).collect();
        if clipped.chars().count() < line.chars().count() {
            out.push_str(&clipped);
            out.push('…');
        } else {
            out.push_str(&clipped);
        }
        out.push('\n');
        shown += 1;
    }
    let total = text.lines().count();
    if total > shown {
        out.push_str(&format!("▸ {} more line(s)", total - shown));
    } else if out.ends_with('\n') {
        out.pop();
    }
    out
}

fn tool_details(result: &ToolResult) -> String {
    let mut text = result.content.clone();
    if let Some(details) = &result.details {
        text.push('\n');
        text.push_str(&compact_json(details));
    }
    clip_details(&text)
}

fn thought_title(text: &str) -> String {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .map(|line| truncate_width(line.trim(), 80))
        .unwrap_or_else(|| "Thought".to_string())
}

/// The most assistant prose the transcript renders. Layout is recomputed from
/// the stored text on every frame; a model that emits one enormous line (a
/// minified JSON blob, a base64 payload) would otherwise make each frame take
/// seconds. The session file still holds the full message.
const MAX_MESSAGE_CHARS: usize = 16 * 1024;

fn display_text(text: &str) -> std::borrow::Cow<'_, str> {
    let mut chars = text.chars();
    let mut clipped = String::with_capacity(MAX_MESSAGE_CHARS);
    for _ in 0..MAX_MESSAGE_CHARS {
        match chars.next() {
            Some(ch) => clipped.push(ch),
            // The whole message fits; borrow it instead of copying.
            None => return std::borrow::Cow::Borrowed(text),
        }
    }
    if chars.next().is_none() {
        return std::borrow::Cow::Borrowed(text);
    }
    clipped.push_str("\n… truncated for display (the session file has the full text)");
    std::borrow::Cow::Owned(clipped)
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
pub async fn run(worker: Worker, log: Arc<TuiLog>) -> std::io::Result<()> {
    App::new(worker).run(log).await
}

fn display_width(text: &str) -> usize {
    use unicode_width::UnicodeWidthStr;
    text.width()
}

/// The second status row's context readout: `123.4K (24%)` when the provider
/// advertises a window, or just the total when it does not.
fn context_status(tokens: u64, window: Option<u64>) -> Option<String> {
    if tokens == 0 {
        return None;
    }
    let total = compact_tokens(tokens);
    Some(match window.filter(|window| *window > 0) {
        Some(window) => format!("{total} ({}%)", tokens.saturating_mul(100) / window),
        None => total,
    })
}

/// Compact token counts: `950`, `9.9K`, `123.4K`, `1.2M`.
fn compact_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    if tokens < 1_000_000 {
        let value = tokens as f64 / 1_000.0;
        if (value - value.round()).abs() < 0.05 {
            return format!("{value:.0}K");
        }
        return format!("{value:.1}K");
    }
    let value = tokens as f64 / 1_000_000.0;
    if (value - value.round()).abs() < 0.05 {
        format!("{value:.0}M")
    } else {
        format!("{value:.1}M")
    }
}

/// Append a status span, truncating it to the remaining cells.
fn push_status_span(
    spans: &mut Vec<Span<'static>>,
    text: &str,
    color: Color,
    remaining: &mut usize,
) {
    if *remaining == 0 {
        return;
    }
    let text = truncate_width(text, *remaining);
    *remaining = remaining.saturating_sub(display_width(&text));
    spans.push(Span::styled(text, Style::default().fg(color)));
}

/// `#rrggbb` or `#rgb` to a ratatui colour.
fn parse_hex_color(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#')?;
    let expand = |value: &str| u8::from_str_radix(value, 16).ok();
    match hex.len() {
        6 => Some(Color::Rgb(
            expand(&hex[0..2])?,
            expand(&hex[2..4])?,
            expand(&hex[4..6])?,
        )),
        3 => {
            let r = expand(&hex[0..1])?;
            let g = expand(&hex[1..2])?;
            let b = expand(&hex[2..3])?;
            Some(Color::Rgb(r * 17, g * 17, b * 17))
        }
        _ => None,
    }
}

pub(crate) fn truncate_width(text: &str, max: usize) -> String {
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

    /// Every built-in status component with the current values, merged with
    /// the plugin items sampled from Scheme. A plugin item with a built-in id
    /// replaces that built-in; an empty text hides it.
    fn status_items(&self) -> Vec<StatusItem> {
        // "ready" is noise: idle means no activity segment at all.
        let activity = if self.activity == "ready" {
            ""
        } else {
            self.activity.as_str()
        };
        let provider = self.worker.provider_name();
        let context = context_status(self.context_tokens, self.context_window);
        let mut builtins = builtin_below_items(
            &shorten_home(&self.cwd),
            &self.session_id,
            context.as_deref(),
            self.scroll.is_following(),
        );
        builtins.extend(builtin_composer_items(
            &self.active_agent,
            activity,
            &model_label(&self.model),
            &provider_label(&provider),
            self.effort.as_deref(),
        ));
        merge_status_items(builtins, self.scheme_status_items())
    }

    /// Project Scheme registrations into the same model as the built-ins. An
    /// unknown region or side is ignored rather than guessed: the bridges
    /// validate both, and a stale registration should not move to the wrong
    /// edge.
    fn scheme_status_items(&self) -> Vec<StatusItem> {
        self.scheme_status
            .iter()
            .filter_map(|entry| {
                let region = StatusRegion::parse(&entry.region)?;
                let side = StatusSide::parse(&entry.side)?;
                Some(StatusItem::new(
                    entry.name.clone(),
                    region,
                    side,
                    entry.order,
                    entry.text.clone(),
                ))
            })
            .collect()
    }
}

/// Which half-block edge of the composer panel is being drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Top,
    Bottom,
}

/// The overview's key map, separated from the app so every documented key has
/// one testable answer. Printable keys in the list close the panel instead of
/// typing into a hidden composer; in the preview `s`, `Tab` and `r` are
/// deliberate commands and other printable keys are swallowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelKey {
    Close,
    ClosePreview,
    Next,
    Previous,
    PageUp,
    PageDown,
    Open,
    Cancel,
    Filter,
    Switch,
    Retry,
    Ignore,
}

fn panel_key(key: KeyEvent, preview: bool) -> PanelKey {
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return match key.code {
            KeyCode::Char('d') => PanelKey::Cancel,
            KeyCode::Char('a') => PanelKey::Filter,
            KeyCode::Char('c') => PanelKey::Close,
            _ => PanelKey::Ignore,
        };
    }
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
    if key.code == KeyCode::Esc {
        return if preview {
            PanelKey::ClosePreview
        } else {
            PanelKey::Close
        };
    }
    if preview {
        return match key.code {
            KeyCode::Up => PanelKey::Previous,
            KeyCode::Down => PanelKey::Next,
            KeyCode::PageUp => PanelKey::PageUp,
            KeyCode::PageDown => PanelKey::PageDown,
            KeyCode::Char('s') | KeyCode::Tab if plain => PanelKey::Switch,
            KeyCode::Char('r') if plain => PanelKey::Retry,
            _ => PanelKey::Ignore,
        };
    }
    match key.code {
        KeyCode::Up => PanelKey::Previous,
        KeyCode::Down => PanelKey::Next,
        KeyCode::PageUp => PanelKey::PageUp,
        KeyCode::PageDown => PanelKey::PageDown,
        KeyCode::Enter => PanelKey::Open,
        KeyCode::Char(_) if plain => PanelKey::Close,
        _ => PanelKey::Ignore,
    }
}

/// Down opens the overview only at the absolute visual end of the composer,
/// never while history is being browsed, a selection is active or a shell
/// command is being typed. An empty composer is the visual end; pressing Down
/// there opens the empty state instead of doing nothing, which is how the
/// gesture is discovered.
fn down_opens_overview(
    input: &mut TextField,
    state: &TextInputState,
    width: u16,
    shell_mode: bool,
) -> bool {
    !shell_mode && !state.is_browsing() && !input.has_selection() && input.is_at_visual_end(width)
}

/// The half-step edge rows: one above the text and one below the statusline.
const COMPOSER_EDGE_ROWS: u16 = 2;
/// A single blank interior row between the input and the statusline.
const COMPOSER_GAP_ROWS: u16 = 1;
/// The agent/model statusline row inside the panel.
const COMPOSER_STATUS_ROWS: u16 = 1;

/// The panel height for an editable text area of `input_height` rows.
fn composer_panel_height(input_height: u16) -> u16 {
    input_height
        .saturating_add(COMPOSER_GAP_ROWS)
        .saturating_add(COMPOSER_STATUS_ROWS)
        .saturating_add(COMPOSER_EDGE_ROWS)
}

/// The splash composer is about two-thirds of the screen, with a readable
/// floor on narrow terminals. The draw path centres it.
fn splash_panel_width(width: u16) -> u16 {
    let target = (u32::from(width) * 2 / 3).max(36) as u16;
    target.min(width)
}

/// The width an input line is actually rendered into. On the splash the
/// composer is narrower than the screen, and the text field derives its word
/// wrapping from this width, so the draw path must measure it here rather
/// than at the full terminal width.
fn composer_input_width(width: u16, splash: bool) -> u16 {
    if splash {
        splash_panel_width(width)
    } else {
        width
    }
}

fn darken(color: Color) -> Color {
    match color {
        Color::Rgb(red, green, blue) => Color::Rgb(red / 2, green / 2, blue / 2),
        _ => Color::DarkGray,
    }
}

/// The controller's clipboard sink: mirrors every kill to the OS clipboard
/// without blocking the event loop.
struct KillSink {
    backend: Arc<dyn clipboard::ClipboardBackend>,
    pending: Arc<(Mutex<usize>, Condvar)>,
}

impl ClipboardSink for KillSink {
    fn copy(&self, text: &str) {
        clipboard::emit_osc52(text);
        let backend = Arc::clone(&self.backend);
        let gate = Arc::clone(&self.pending);
        let text = text.to_owned();
        {
            let mut pending = lock_pending(&gate.0);
            *pending = pending.saturating_add(1);
        }
        tokio::task::spawn_blocking(move || {
            let _pending = PendingCopy(gate);
            let _ = backend.copy(&text);
        });
    }
}

/// The border colour of the composer, which says where the line will go: a
/// slash command, a Scheme form, or a prompt to the model. Shell mode is a mode
/// rather than a content prefix, so it is decided by [`composer_border`].
/// `sent_history` is true only while a recalled sent entry is shown, so the
/// unsent draft keeps the normal prompt colour.
fn composer_color(theme: Theme, content: &str, sent_history: bool) -> Color {
    if content.starts_with('/') {
        theme.secondary
    } else if content.starts_with(',') {
        theme.info
    } else if sent_history {
        darken(theme.primary)
    } else {
        theme.primary
    }
}

/// Shell mode wins over the content prefixes: while it is active the buffer is
/// a command, so `/` and `,` are ordinary characters even though a normal
/// composer would colour them as entry points.
fn composer_border(theme: Theme, shell_mode: bool, content: &str, sent_history: bool) -> Color {
    if shell_mode {
        theme.accent
    } else {
        composer_color(theme, content, sent_history)
    }
}

/// `!`, shifted or not, is the shell-mode trigger. An explicit Control, Alt or
/// Super chord is a different key and never reaches the composer as text.
fn shell_trigger_key(key: crossterm::event::KeyEvent) -> bool {
    key.code == KeyCode::Char('!')
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

/// Backspace exits shell mode when there is nothing before the cursor. With an
/// empty command that is the natural "back out of the mode" gesture; the key
/// is consumed, not passed to an empty buffer.
fn shell_backspace_exits(cursor: Position) -> bool {
    cursor.row == 0 && cursor.col == 0
}

/// Decrements the outstanding-copy count even if a clipboard worker panics,
/// so a following ^Y cannot wait forever.
struct PendingCopy(Arc<(Mutex<usize>, Condvar)>);

/// How many agent events one loop iteration consumes before it returns to
/// reading the keyboard and ticking the spinner.
const MAX_EVENTS_PER_FRAME: usize = 128;

/// How many already-queued terminal events one loop iteration folds before it
/// draws. A scroll flood must not starve keys, agent events or the ticker.
const MAX_TERMINAL_EVENTS_PER_FRAME: usize = 128;

/// Whether a terminal event wants a frame immediately or was folded into the
/// pending wheel scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalEffect {
    /// A key, paste, click, resize, or other event that should be visible now.
    Immediate,
    /// A wheel notch that joined the batch and will be applied once.
    CoalescedScroll,
}

/// How long a second or third click still counts as multi-click.
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(400);

/// How long a status-row confirmation such as `Copied 42 chars` stays up.
const FLASH_DURATION: Duration = Duration::from_secs(2);

/// Minimum gap between transcript renders while events are arriving. Input and
/// explicit redraws bypass it; the spinner still moves at its own tick rate.
const FRAME_INTERVAL: Duration = Duration::from_millis(50);

/// What the background Scheme sampler observed for one frame: the status-row
/// segments, the pane lines and the registry generation they came from.
struct SchemeSnapshot {
    status: Vec<StatusSegment>,
    panes: Vec<(String, Vec<String>)>,
    footer: Vec<String>,
    composer: Vec<String>,
    generation: u64,
    table_border: TableBorderStyle,
    palette: Palette,
    context_window: Option<u64>,
    spinner: SpinnerSpec,
    notes: Vec<String>,
    title: Option<String>,
}

/// A finished shell command, addressed back to the panel it created.
struct ShellOutcome {
    block: usize,
    result: ToolResult,
}

impl Drop for PendingCopy {
    fn drop(&mut self) {
        let mut pending = lock_pending(&self.0.0);
        *pending = pending.saturating_sub(1);
        self.0.1.notify_all();
    }
}

/// A poisoned outstanding-copy counter must not wedge the next yank; the
/// count is still valid and the clipboard write already finished or panicked.
fn lock_pending(counter: &Mutex<usize>) -> std::sync::MutexGuard<'_, usize> {
    counter
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Track double- and triple-click runs. The same cell (or a neighbour, since a
/// terminal may jitter by one column) within the window advances the count; a
/// fourth click starts a new run.
fn next_click(last: &mut Option<(Instant, CellPos, u8)>, pos: CellPos) -> u8 {
    let now = Instant::now();
    let count = match *last {
        Some((at, previous, count))
            if now.duration_since(at) <= DOUBLE_CLICK_WINDOW
                && previous.row == pos.row
                && previous.col.abs_diff(pos.col) <= 1 =>
        {
            if count >= 3 {
                1
            } else {
                count + 1
            }
        }
        _ => 1,
    };
    *last = Some((now, pos, count));
    count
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
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => "<s-enter>".to_string(),
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => "<m-enter>".to_string(),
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

/// Only explicit whole-buffer or line kills are mirrored to the OS clipboard.
/// Word deletion is a local edit; initializing arboard for it can produce
/// compositor warnings that corrupt a TUI.
fn mirrors_clipboard(input: Input) -> bool {
    matches!(
        input,
        Input::ClearAll | Input::KillToLineStart | Input::KillToLineEnd
    )
}

/// Only an ordinary note or an explicitly transcript-visible tag gets a
/// transcript block. Hidden, panel and unknown visibilities are sampled by
/// other surfaces or not at all.
fn draws_in_transcript(history: &History) -> bool {
    match history.tags.as_ref().map(|tags| tags.visibility) {
        None | Some(Visibility::Transcript) => true,
        Some(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use intron_core::session::Tags;

    #[test]
    fn hidden_and_panel_tags_do_not_draw_transcript_blocks() {
        assert!(draws_in_transcript(&History::new("Brief", "note")));
        assert!(draws_in_transcript(&History::tag(
            Tags::new("progress").with_visibility(Visibility::Transcript)
        )));
        assert!(!draws_in_transcript(&History::tag(Tags::new("progress"))));
        assert!(!draws_in_transcript(&History::tag(
            Tags::new("progress").with_visibility(Visibility::Panel)
        )));
    }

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
            "help", "quit", "clear", "model", "effort", "agent", "provider", "abort", "tools",
            "skills", "session", "image", "recap", "deploy",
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
        let mut state = TextInputState::new();
        let mut popup = command_popup();
        assert!(popup.sync_from_input(&input.content()));

        assert_eq!(
            handle_command_popup_input(&mut input, &mut state, &mut popup, Input::Tab),
            CommandPopupResponse::Consumed
        );
        assert_eq!(input.content(), "/model ");
        assert_eq!(input.content().matches('/').count(), 1);
        assert!(!popup.is_visible());

        // Completion is one undoable replacement, not an untracked reset.
        assert!(state.undo(&mut input));
        assert_eq!(input.content(), "/mo");
        assert!(state.redo(&mut input));
        assert_eq!(input.content(), "/model ");
    }

    #[test]
    fn enter_acceptance_completes_and_submits_the_command() {
        let mut input = typed_input("/mo");
        let mut state = TextInputState::new();
        let mut popup = command_popup();
        assert!(popup.sync_from_input(&input.content()));

        assert_eq!(
            handle_command_popup_input(&mut input, &mut state, &mut popup, Input::Enter),
            CommandPopupResponse::Submit("/model ".to_string())
        );
        assert_eq!(input.content(), "/model ");
        assert!(!popup.is_visible());
    }

    #[test]
    fn enter_on_the_exact_command_still_submits() {
        let mut input = typed_input("/model");
        let mut state = TextInputState::new();
        let mut popup = command_popup();
        assert!(popup.sync_from_input(&input.content()));

        assert_eq!(
            handle_command_popup_input(&mut input, &mut state, &mut popup, Input::Enter),
            CommandPopupResponse::Submit("/model ".to_string())
        );
        assert_eq!(input.content(), "/model ");
        assert!(!popup.is_visible());
    }

    #[test]
    fn navigation_keys_are_consumed_by_the_popup() {
        let mut input = typed_input("/");
        let mut state = TextInputState::new();
        let mut popup = command_popup();
        assert!(popup.sync_from_input(&input.content()));
        let before = popup.popup().selected_index();

        assert_eq!(
            handle_command_popup_input(&mut input, &mut state, &mut popup, Input::Down),
            CommandPopupResponse::Consumed
        );
        assert_ne!(popup.popup().selected_index(), before);
        assert_eq!(input.content(), "/");

        assert_eq!(
            handle_command_popup_input(&mut input, &mut state, &mut popup, Input::Esc),
            CommandPopupResponse::Consumed
        );
        assert!(!popup.is_visible());
        assert_eq!(input.content(), "/");
    }

    #[test]
    fn model_picker_marks_current_and_selects_the_navigated_id() {
        let models = vec![
            ModelChoice {
                id: "mock/alpha".to_string(),
                current: true,
                ..ModelChoice::default()
            },
            ModelChoice {
                id: "mock/beta".to_string(),
                current: false,
                ..ModelChoice::default()
            },
            ModelChoice {
                id: "mock/gamma".to_string(),
                current: false,
                ..ModelChoice::default()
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

    #[test]
    fn model_arguments_split_query_and_effort() {
        assert_eq!(parse_model_argument("/model"), None);
        assert_eq!(parse_model_argument("/modelx hai"), None);
        assert_eq!(
            parse_model_argument("/model "),
            Some(ModelArgument::Model {
                query: String::new()
            })
        );
        assert_eq!(
            parse_model_argument("/model hai"),
            Some(ModelArgument::Model {
                query: "hai".to_string()
            })
        );
        assert_eq!(
            parse_model_argument("/model haiku "),
            Some(ModelArgument::Effort {
                query: "haiku".to_string(),
                effort: String::new()
            })
        );
        assert_eq!(
            parse_model_argument("/model haiku high"),
            Some(ModelArgument::Effort {
                query: "haiku".to_string(),
                effort: "high".to_string()
            })
        );
    }

    fn type_text(state: &mut TextInputState, field: &mut TextField, text: &str) {
        for ch in text.chars() {
            let input = if ch == '\n' {
                Input::Newline
            } else {
                Input::Char(ch)
            };
            let _ = state.handle(field, input, 80);
        }
    }

    fn press(state: &mut TextInputState, field: &mut TextField, code: KeyCode) -> InputOutcome {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        state.handle(field, Input::from(key), 80)
    }

    #[test]
    fn composer_draft_survives_history_browsing() {
        let mut field = typed_input("");
        let mut state = TextInputState::new();

        // Submit "first" the way the app does: the controller records it.
        type_text(&mut state, &mut field, "first");
        assert_eq!(
            state.handle(&mut field, Input::Enter, 80),
            InputOutcome::Submit("first".to_string())
        );
        assert_eq!(field.content(), "");
        assert_eq!(state.history.sent_texts().collect::<Vec<_>>(), ["first"]);

        // Type a draft. The first Up only moves to the visual start, the
        // second recalls history.
        type_text(&mut state, &mut field, "new");
        assert_eq!(
            press(&mut state, &mut field, KeyCode::Up),
            InputOutcome::Edited
        );
        assert_eq!(field.cursor(), Position::new(0, 0));
        assert!(!state.is_browsing());
        assert_eq!(
            press(&mut state, &mut field, KeyCode::Up),
            InputOutcome::HistoryBrowsing(true)
        );
        assert_eq!(field.content(), "first");
        assert!(state.history.current_is_sent());

        // Down restores the unsent composer draft, which is not a sent entry.
        assert_eq!(
            press(&mut state, &mut field, KeyCode::Down),
            InputOutcome::HistoryBrowsing(true)
        );
        assert_eq!(field.content(), "new");
        assert!(!state.history.current_is_sent());
    }

    #[test]
    fn editing_a_recalled_entry_creates_an_unsent_copy() {
        let mut field = typed_input("");
        let mut state = TextInputState::new();
        state.history.record("first");
        type_text(&mut state, &mut field, "new");
        let _ = press(&mut state, &mut field, KeyCode::Up);
        let _ = press(&mut state, &mut field, KeyCode::Up);
        assert_eq!(field.content(), "first");

        type_text(&mut state, &mut field, "!");
        assert_eq!(field.content(), "first!");
        assert_eq!(state.history.current_text(), Some("first!"));
        assert!(!state.history.current_is_sent());
        assert_eq!(state.history.sent_texts().collect::<Vec<_>>(), ["first"]);

        // Up returns to the composer draft, then to the untouched sent entry.
        let _ = press(&mut state, &mut field, KeyCode::Up);
        assert_eq!(field.content(), "new");
        let _ = press(&mut state, &mut field, KeyCode::Up);
        assert_eq!(field.content(), "first");
        assert!(state.history.current_is_sent());
    }

    #[test]
    fn ctrl_u_kills_the_whole_buffer_and_mirrors_it() {
        use std::cell::RefCell;

        #[derive(Default)]
        struct Recorder(RefCell<Vec<String>>);

        impl ClipboardSink for Recorder {
            fn copy(&self, text: &str) {
                self.0.borrow_mut().push(text.to_string());
            }
        }

        let mut field = typed_input("one two");
        let mut state = TextInputState::new();
        let recorder = Recorder::default();
        let outcome = state.handle_with_clipboard(
            &mut field,
            Input::from(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            80,
            Some(&recorder),
        );
        assert_eq!(outcome, InputOutcome::Edited);
        assert_eq!(field.content(), "");
        assert_eq!(state.kill.yank(), Some("one two"));
        assert_eq!(recorder.0.borrow().as_slice(), &["one two".to_string()]);
    }

    #[derive(Default)]
    struct FakeClipboard {
        copied: Mutex<Vec<String>>,
    }

    impl clipboard::ClipboardBackend for FakeClipboard {
        fn copy(&self, text: &str) -> bool {
            self.copied
                .lock()
                .expect("fake clipboard mutex")
                .push(text.to_string());
            true
        }

        fn paste(&self) -> Option<String> {
            None
        }
    }

    async fn wait_for_pending(gate: &Arc<(Mutex<usize>, Condvar)>) {
        let gate = Arc::clone(gate);
        tokio::task::spawn_blocking(move || {
            let mut pending = lock_pending(&gate.0);
            while *pending > 0 {
                pending = gate
                    .1
                    .wait(pending)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        })
        .await
        .expect("pending gate worker");
    }

    #[tokio::test]
    async fn clipboard_sink_mirrors_kills_to_the_backend() {
        let backend = Arc::new(FakeClipboard::default());
        let pending = Arc::new((Mutex::new(0), Condvar::new()));
        let sink = KillSink {
            backend: backend.clone(),
            pending: Arc::clone(&pending),
        };

        sink.copy("killed");
        wait_for_pending(&pending).await;

        assert_eq!(
            backend
                .copied
                .lock()
                .expect("fake clipboard mutex")
                .as_slice(),
            ["killed"]
        );
    }

    #[tokio::test]
    async fn a_drag_release_copies_the_visible_transcript_once() {
        let area = Rect::new(0, 0, 12, 2);
        let mut buffer = Buffer::empty(area);
        buffer.set_string(0, 0, "hello world", Style::default());
        buffer.set_string(0, 1, "second line", Style::default());
        let snapshot = TranscriptSnapshot::capture(area, &buffer);

        let mut state = SelectionState::default();
        state.press(CellPos::new(0, 6));
        assert!(state.drag(CellPos::new(1, 5)));
        let selection = state.release().expect("a drag is a selection");
        let text = snapshot.selection_text(selection);
        assert_eq!(text, "world\nsecond");

        let backend = Arc::new(FakeClipboard::default());
        let pending = Arc::new((Mutex::new(0), Condvar::new()));
        let sink = KillSink {
            backend: backend.clone(),
            pending: Arc::clone(&pending),
        };
        sink.copy(&text);
        wait_for_pending(&pending).await;

        assert_eq!(
            backend
                .copied
                .lock()
                .expect("fake clipboard mutex")
                .as_slice(),
            ["world\nsecond"]
        );
        assert_eq!(state.release(), None, "release copies exactly once");
    }

    #[test]
    fn readline_word_kill_spellings_all_delete_a_word() {
        for key in [
            KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT),
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
        ] {
            assert_eq!(Input::from(key), Input::DeleteWordBackward);
        }
    }

    #[test]
    fn modifier_enter_is_named_distinctly_from_plain_enter() {
        let shift = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
        assert_eq!(Input::from(shift), Input::Newline);
        assert_eq!(key_name(shift).as_deref(), Some("<s-enter>"));
        let alt = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        assert_eq!(Input::from(alt), Input::Newline);
        assert_eq!(key_name(alt).as_deref(), Some("<m-enter>"));
        let plain = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(Input::from(plain), Input::Enter);
        assert_eq!(key_name(plain).as_deref(), Some("<enter>"));
    }
    #[test]
    fn the_composer_border_says_where_the_line_will_go() {
        let theme = Theme::default();
        // Commands and Scheme: each prefix has its own colour, and neither is
        // the prompt colour.
        assert_eq!(composer_color(theme, "/model", false), theme.secondary);
        assert_eq!(composer_color(theme, ",(host/now)", false), theme.info);
        // A literal `!` is ordinary text now. Shell mode is a mode, not a
        // content prefix, so the border does not react to the character.
        assert_eq!(composer_color(theme, "!ls -la", false), theme.primary);
        assert_eq!(composer_color(theme, "hello", false), theme.primary);
        // Browsing history darkens the prompt colour but never overrides a
        // prefix: a recalled `/model` still reads as a command.
        assert_eq!(composer_color(theme, "hello", true), darken(theme.primary));
        assert_eq!(composer_color(theme, "!ls", true), darken(theme.primary));
        assert_eq!(composer_color(theme, " ≠ ", false), theme.primary);
    }

    #[test]
    fn shell_mode_owns_the_accent_border_regardless_of_content() {
        let theme = Theme::default();
        assert_eq!(composer_border(theme, true, "", false), theme.accent);
        assert_eq!(composer_border(theme, true, "pwd", false), theme.accent);
        assert_eq!(composer_border(theme, false, "", false), theme.primary);
    }

    #[test]
    fn bang_is_only_a_mode_trigger_outside_modified_chords() {
        let bang = KeyEvent::new(KeyCode::Char('!'), KeyModifiers::SHIFT);
        assert!(shell_trigger_key(bang));
        assert!(shell_trigger_key(KeyEvent::new(
            KeyCode::Char('!'),
            KeyModifiers::NONE
        )));
        assert!(!shell_trigger_key(KeyEvent::new(
            KeyCode::Char('!'),
            KeyModifiers::ALT
        )));
        assert!(!shell_trigger_key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::NONE
        )));
    }

    #[test]
    fn backspace_at_the_start_of_the_command_leaves_shell_mode() {
        assert!(shell_backspace_exits(Position::new(0, 0)));
        assert!(!shell_backspace_exits(Position::new(0, 1)));
        assert!(!shell_backspace_exits(Position::new(1, 0)));
    }

    #[test]
    fn activity_details_keep_a_bounded_expansion() {
        let body: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let details = clip_details(&body);
        assert!(details.contains("line 79"), "{details}");
        assert!(!details.contains("line 80\n"), "{details}");
        assert!(details.contains("920 more line(s)"), "{details}");
    }

    #[test]
    fn activity_details_clip_one_enormous_line() {
        let line = "x".repeat(100_000);
        let details = clip_details(&line);
        assert!(details.chars().count() <= 2001);
        assert!(details.ends_with('…'), "{details}");
    }

    #[test]
    fn empty_activity_details_are_empty() {
        assert_eq!(clip_details(""), "");
    }

    #[test]
    fn tool_names_map_to_activity_kinds_and_titles() {
        assert_eq!(activity_kind("bash"), ActivityKind::Command);
        assert_eq!(activity_kind("edit"), ActivityKind::Edit);
        assert_eq!(activity_kind("read"), ActivityKind::Read);
        assert_eq!(activity_kind("skill_load"), ActivityKind::Tool);
        assert_eq!(
            activity_title("bash", &serde_json::json!({"command": "cargo test\nmore"})),
            "cargo test"
        );
        assert_eq!(
            activity_title("edit", &serde_json::json!({"path": "src/main.rs"})),
            "src/main.rs"
        );
    }

    #[test]
    fn enormous_assistant_messages_are_clipped_for_display() {
        let text = "a".repeat(MAX_MESSAGE_CHARS + 100);
        let shown = display_text(&text);
        assert!(shown.chars().count() < text.chars().count());
        assert!(shown.ends_with("full text)"));
        let small = "hello";
        assert!(matches!(display_text(small), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn context_status_shows_a_total_and_percentage() {
        assert_eq!(context_status(0, Some(1_000_000)), None);
        assert_eq!(
            context_status(123_400, Some(500_000)).as_deref(),
            Some("123.4K (24%)")
        );
        assert_eq!(
            context_status(1_200_000, Some(1_000_000)).as_deref(),
            Some("1.2M (120%)")
        );
        assert_eq!(context_status(9_900, None).as_deref(), Some("9.9K"));
        assert_eq!(compact_tokens(950), "950");
        assert_eq!(compact_tokens(9_900), "9.9K");
        assert_eq!(compact_tokens(12_000), "12K");
        assert_eq!(compact_tokens(123_400), "123.4K");
        assert_eq!(compact_tokens(1_200_000), "1.2M");
    }

    #[test]
    fn the_composer_panel_is_a_half_step_around_input_and_statusline() {
        // The text area keeps its own required height; one blank interior row
        // separates it from the statusline; the two half-block edges surround
        // the panel.
        assert_eq!(composer_panel_height(1), 1 + 1 + 1 + 2);
        assert_eq!(composer_panel_height(3), 3 + 1 + 1 + 2);
        assert_eq!(COMPOSER_GAP_ROWS, 1);
        assert_eq!(COMPOSER_STATUS_ROWS, 1);
        assert_eq!(COMPOSER_EDGE_ROWS, 2);
    }

    #[test]
    fn status_segments_use_single_space_separators() {
        assert_eq!(STATUS_SEPARATOR, " · ");
        assert!(!STATUS_SEPARATOR.contains("  ·  "));
    }

    #[test]
    fn the_splash_input_wraps_at_the_panel_width_not_the_screen_width() {
        // The splash composer is two-thirds of the screen, so a draft measured
        // at the screen width would keep running past the panel edge without
        // wrapping. The splash input must be measured at the panel's width.
        let screen = 120;
        let panel = splash_panel_width(screen);
        assert!(panel < screen, "the splash composer is narrower");
        assert_eq!(composer_input_width(screen, true), panel);
        assert_eq!(composer_input_width(screen, false), screen);

        // A draft that overflows the panel but not the screen grows the input
        // by one row only when it is measured at the panel width.
        let draft = "x".repeat(usize::from(panel) + 4);
        let measured = |width: u16| {
            let mut input = TextField::new(Theme::default());
            input.set_padding(promptui_core::widgets::padding::Padding::symmetric(1, 0));
            input.set_min_height(1);
            input.set_content(&draft, Position::new(0, draft.chars().count()));
            input.required_height(width)
        };
        let at_panel = measured(panel);
        let at_screen = measured(screen);
        assert!(
            at_panel > at_screen,
            "the panel-width measurement is the one that wraps: {at_panel} vs {at_screen}"
        );
    }

    /// Tests that boot a worker touch the process-wide Scheme host and XDG
    /// environment variables. There is intentionally one such test in this
    /// binary; a second `Worker::new` would fail because the host is global.
    fn isolate_xdg(root: &std::path::Path) {
        for (name, dir) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ] {
            let path = root.join(dir);
            std::fs::create_dir_all(&path).expect("xdg dir");
            unsafe {
                std::env::set_var(name, path);
            }
        }
    }

    async fn mock_worker(root: &std::path::Path) -> Worker {
        Worker::new(intron_server::WorkerOptions {
            cwd: Some(root.to_path_buf()),
            provider: Some("mock".to_string()),
            no_init: true,
            no_skills: true,
            ..intron_server::WorkerOptions::default()
        })
        .await
        .expect("mock worker")
    }

    fn choice_with_efforts(
        id: &str,
        current: bool,
        efforts: &[&str],
        default_effort: Option<&str>,
    ) -> ModelChoice {
        ModelChoice {
            id: id.to_string(),
            current,
            efforts: efforts.iter().map(|level| level.to_string()).collect(),
            default_effort: default_effort.map(str::to_string),
            effort: default_effort.map(str::to_string),
        }
    }

    async fn model_argument_scenarios(worker: Worker) {
        let mut app = App::new(worker);
        let haiku = "mock/claude-haiku-5-5";
        app.on_models_listed(Ok(vec![
            choice_with_efforts(haiku, false, &["low", "medium", "high"], Some("high")),
            choice_with_efforts(
                "mock/claude-haiku-4-5",
                false,
                &["low", "medium", "high"],
                Some("high"),
            ),
            choice_with_efforts(
                "mock/scripted",
                true,
                &["low", "medium", "high"],
                Some("medium"),
            ),
        ]));

        // The argument popup is inert when the composer is not a /model
        // argument; Enter must fall through to normal submission.
        assert!(app.argument_completion.is_none());
        app.input.set_content("hello", Position::new(0, 5));
        app.sync_command_popup();
        assert!(app.argument_completion.is_none());
        assert!(!app.handle_argument_completion_key(Input::Enter));

        app.input
            .set_content("/model hai", Position::new(0, "/model hai".chars().count()));
        app.sync_command_popup();
        {
            let completion = app
                .argument_completion
                .as_ref()
                .expect("/model hai opens the argument popup");
            assert_eq!(completion.kind, ArgumentKind::Models);
            let labels: Vec<&str> = completion
                .popup
                .visible_items()
                .map(|entry| entry.label.as_str())
                .collect();
            assert_eq!(labels.first().copied(), Some(haiku));
            assert_eq!(
                completion
                    .popup
                    .selected_item()
                    .map(|entry| entry.label.as_str()),
                Some(haiku)
            );
        }
        assert_eq!(app.resolve_model_query("hai"), haiku);
        assert!(app.handle_argument_completion_key(Input::Enter));
        assert_eq!(app.model, haiku, "the best fuzzy match is applied");
        assert_eq!(app.input.content(), "");
        assert!(app.argument_completion.is_none());

        // A trailing space offers the model's advertised levels; the default
        // is preselected so Enter without navigation picks it.
        app.input.set_content(
            "/model haiku ",
            Position::new(0, "/model haiku ".chars().count()),
        );
        app.sync_command_popup();
        {
            let completion = app
                .argument_completion
                .as_ref()
                .expect("/model haiku space opens the effort popup");
            assert_eq!(completion.kind, ArgumentKind::Efforts);
            assert_eq!(completion.model.as_deref(), Some(haiku));
            let labels: Vec<&str> = completion
                .popup
                .visible_items()
                .map(|entry| entry.label.as_str())
                .collect();
            assert_eq!(labels, ["low", "medium", "high"]);
            assert_eq!(
                completion
                    .popup
                    .selected_item()
                    .map(|entry| entry.label.as_str()),
                Some("high")
            );
        }
        assert!(app.handle_argument_completion_key(Input::Enter));
        assert_eq!(app.effort.as_deref(), Some("high"));
        assert_eq!(app.model, haiku);

        // `/model haiku low` sets both directly.
        app.input.set_content(
            "/model haiku low",
            Position::new(0, "/model haiku low".chars().count()),
        );
        app.sync_command_popup();
        assert!(app.handle_argument_completion_key(Input::Enter));
        assert_eq!(app.effort.as_deref(), Some("low"));

        // Esc dismisses and keeps the typed text; the same text must not
        // reopen the popup until it changes.
        app.input
            .set_content("/model hai", Position::new(0, "/model hai".chars().count()));
        app.sync_command_popup();
        assert!(app.argument_completion.is_some());
        assert!(app.handle_argument_completion_key(Input::Esc));
        assert!(app.argument_completion.is_none());
        app.sync_command_popup();
        assert!(
            app.argument_completion.is_none(),
            "Esc stays dismissed until the text changes"
        );
        app.input.set_content(
            "/model hai5",
            Position::new(0, "/model hai5".chars().count()),
        );
        app.sync_command_popup();
        assert!(app.argument_completion.is_some());

        // The agent catalog is display state: /agent Plan selects and persists
        // the label without touching the model or the tool registry.
        assert_eq!(app.agent.current(), "Build");
        app.accept_agent("plan".to_string());
        assert_eq!(app.agent.current(), "Plan");
        assert_eq!(app.worker.agent(), "Plan");
        assert_eq!(app.worker.agents(), ["Build", "Plan"]);
        app.accept_agent("Missing".to_string());
        assert_eq!(app.agent.current(), "Plan", "a typo changes nothing");
    }

    /// Blocks in transcript order, with activity placeholders named by what
    /// the transcript actually draws there.
    fn block_kinds(app: &App) -> Vec<&'static str> {
        let activities = app.activities.borrow();
        app.messages
            .blocks()
            .iter()
            .enumerate()
            .map(|(index, block)| {
                if activities.contains_key(&index) {
                    return "activity";
                }
                if app.history_blocks.borrow().contains_key(&index) {
                    return "history";
                }
                match block {
                    ContentBlock::Message { role, .. } => match role {
                        Role::Assistant => "assistant",
                        Role::User => "user",
                        Role::System => "system",
                    },
                    _ => "other",
                }
            })
            .collect()
    }

    /// The text the plain message blocks currently hold. Replayed assistant
    /// prose lives in `replayed_assistants` until the next draw, so include it.
    fn transcript_text(app: &App) -> String {
        let mut lines = Vec::new();
        for block in app.messages.blocks() {
            if let ContentBlock::Message { content, .. } = block {
                for line in &content.lines {
                    lines.push(
                        line.spans
                            .iter()
                            .map(|span| span.content.as_ref())
                            .collect::<String>(),
                    );
                }
            }
        }
        lines.extend(app.replayed_assistants.iter().map(|(_, text)| text.clone()));
        lines.join("\n")
    }

    /// A thought becomes visible when reasoning starts, so it must land above
    /// the answer block rather than trailing below it.
    #[tokio::test]
    async fn worker_backed_transcript_and_model_argument_scenarios() {
        let directory = tempfile::tempdir().expect("tempdir");
        isolate_xdg(directory.path());
        // The Scheme host is process-wide, so all three scenarios share one
        // worker and one app per scenario subscribes to its events.
        let worker = mock_worker(directory.path()).await;

        // Reasoning then prose in one turn: activity above the answer.
        let mut app = App::new(worker.clone());
        assert_eq!(
            app.scene,
            Scene::Splash,
            "a fresh session opens on the splash"
        );
        app.on_agent_event(AgentEvent::TurnStart { turn: 1 });
        app.on_update(MessageUpdate::ThinkingDelta {
            text: "I should check the file.".to_string(),
        });
        assert_eq!(
            app.scene,
            Scene::Chat,
            "transcript content leaves the splash"
        );
        app.on_update(MessageUpdate::Delta {
            text: "Here is the answer.".to_string(),
        });
        let message = intron_core::message::Message::new(
            intron_core::message::Role::Assistant,
            vec![
                intron_core::message::ContentBlock::Thinking {
                    thinking: "I should check the file.".to_string(),
                },
                intron_core::message::ContentBlock::text("Here is the answer."),
            ],
        );
        app.on_agent_event(AgentEvent::MessageEnd { message });
        app.on_agent_event(AgentEvent::TurnEnd { turn: 1 });

        let kinds = block_kinds(&app);
        assert_eq!(
            &kinds[kinds.len() - 2..],
            ["activity", "assistant"],
            "{kinds:?}"
        );
        let activity = kinds.len() - 2;
        {
            let activities = app.activities.borrow();
            let items = activities
                .get(&activity)
                .expect("the thought activity is the block before the answer")
                .items();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].kind, ActivityKind::Thought);
        }

        // A tool-only turn leaves no empty assistant block behind.
        let mut app = App::new(worker.clone());
        app.on_agent_event(AgentEvent::TurnStart { turn: 1 });
        app.on_update(MessageUpdate::ThinkingDelta {
            text: "I need the file list.".to_string(),
        });
        app.on_update(MessageUpdate::ToolCallStart {
            id: "call-1".to_string(),
            name: "bash".to_string(),
        });
        let message = intron_core::message::Message::new(
            intron_core::message::Role::Assistant,
            vec![intron_core::message::ContentBlock::Thinking {
                thinking: "I need the file list.".to_string(),
            }],
        );
        app.on_agent_event(AgentEvent::MessageEnd { message });
        app.on_agent_event(AgentEvent::TurnEnd { turn: 1 });

        let kinds = block_kinds(&app);
        assert_eq!(&kinds[kinds.len() - 1..], ["activity"], "{kinds:?}");
        let activity = kinds.len() - 1;
        {
            let activities = app.activities.borrow();
            let items = activities
                .get(&activity)
                .expect("the tool-only turn activity")
                .items();
            assert_eq!(items.len(), 2);
            assert!(
                items.iter().any(|item| item.kind == ActivityKind::Thought),
                "the streamed reasoning is kept in the activity"
            );
            assert!(
                items.iter().any(|item| item.kind == ActivityKind::Command),
                "the tool call is kept in the activity"
            );
        }

        // Prose before a tool keeps the answer above the activity.
        let mut app = App::new(worker.clone());
        app.on_agent_event(AgentEvent::TurnStart { turn: 1 });
        app.on_update(MessageUpdate::Delta {
            text: "Let me look.".to_string(),
        });
        app.on_update(MessageUpdate::ToolCallStart {
            id: "call-1".to_string(),
            name: "bash".to_string(),
        });

        let kinds = block_kinds(&app);
        assert_eq!(
            &kinds[kinds.len() - 2..],
            ["assistant", "activity"],
            "{kinds:?}"
        );

        // A persisted note is shown live and replayed from the session. The
        // same entry must not become a second block when both paths see it.
        let mut live = App::new(worker.clone());
        assert!(live.history_blocks.borrow().is_empty());
        let entry = worker
            .append_history(History::new(
                "Brief",
                "The turn changed the parser and its tests",
            ))
            .expect("append history");
        let history = entry.history.clone().expect("history payload");
        live.on_agent_event(AgentEvent::History {
            entry_id: entry.id.clone(),
            history: history.clone(),
        });
        assert_eq!(live.history_blocks.borrow().len(), 1);
        assert_eq!(block_kinds(&live), vec!["history"]);
        assert_eq!(live.scene, Scene::Chat, "a live note leaves the splash");
        {
            let blocks = live.history_blocks.borrow();
            let shown = blocks.values().next().expect("one history block");
            assert_eq!(shown.title, "Brief");
        }
        live.command("clear");
        assert_eq!(
            live.scene,
            Scene::Splash,
            "/clear returns to the home scene"
        );

        let mut replay = App::new(worker.clone());
        assert_eq!(replay.history_blocks.borrow().len(), 1);
        replay.on_agent_event(AgentEvent::History {
            entry_id: entry.id.clone(),
            history: history.clone(),
        });
        assert_eq!(
            replay.history_blocks.borrow().len(),
            1,
            "the live event for a replayed entry must not add a second block"
        );

        // Message-plus-note replay: the user prompt, the assistant reply and a
        // later note keep their order on the session path.
        worker
            .prompt("replay me".to_string())
            .await
            .expect("mock prompt");
        worker
            .append_history(History::new("Brief", "after the answer"))
            .expect("append history");
        let ordered = App::new(worker.clone());
        assert_eq!(
            block_kinds(&ordered),
            vec!["history", "user", "assistant", "history"]
        );

        // A real session handoff. The child is a terminal audit record with
        // prose and its own persisted history note; switching replays them in
        // order, and returning restores the parent's exact app view and draft.
        let child_id = "ses_ui_child";
        let child_path = intron_core::session_index::SessionIndex::path_for(child_id);
        let _ = std::fs::remove_file(&child_path);
        let root_id = worker.session_id();
        let mut child = intron_core::session::Session::create_child_with_model(
            &child_path,
            child_id,
            directory.path().display().to_string(),
            &root_id,
            "general",
            "review parser",
            Some("fake/other".to_string()),
            Some("high".to_string()),
        )
        .expect("child session");
        child
            .append_message(intron_core::message::Message::user("Task: review parser"))
            .expect("child user");
        child
            .append_message(intron_core::message::Message::assistant(
                "child answer in order",
            ))
            .expect("child assistant");
        child
            .append_history(History::new("Brief", "child history note"))
            .expect("child history");

        let mut app = App::new(worker.clone());
        app.note("parent marker");
        app.input.set_content(
            "parent draft",
            Position::new(0, "parent draft".chars().count()),
        );
        assert!(app.switch_to_session(child_id));
        assert_eq!(app.session_id, child_id);
        assert_eq!(app.session_stack.len(), 1);
        assert_eq!(app.model, "fake/other");
        assert_eq!(app.effort.as_deref(), Some("high"));
        assert_eq!(app.active_agent, "general");
        assert_eq!(app.worker.scheme().host.session_id(), child_id);
        assert_eq!(
            block_kinds(&app),
            vec!["user", "assistant", "history", "system"],
            "the switched child did not replay in path order"
        );
        assert!(
            app.replayed_assistants
                .iter()
                .any(|(_, text)| text.contains("child answer in order")),
            "{:?}",
            app.replayed_assistants
        );
        assert_eq!(app.history_blocks.borrow().len(), 1);
        assert_eq!(app.input.content(), "");
        app.input.set_content(
            "child draft",
            Position::new(0, "child draft".chars().count()),
        );

        // Alt+Left returns to the saved parent view, not a replayed shell of
        // it: the marker and the parent draft are both still there.
        app.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
        assert_eq!(app.session_id, root_id);
        assert!(app.session_stack.is_empty());
        assert_eq!(app.input.content(), "parent draft");
        assert_eq!(app.worker.scheme().host.session_id(), root_id);
        assert_eq!(app.model, worker.model());
        assert_eq!(app.effort, worker.effort());
        assert!(
            transcript_text(&app).contains("parent marker"),
            "the parent view was not restored"
        );
        assert!(
            !transcript_text(&app).contains("Task: review parser"),
            "the child transcript leaked into the parent"
        );

        // `/parent` is the typed return gesture and pops the same stack.
        assert!(app.switch_to_session(child_id));
        assert_eq!(app.session_id, child_id);
        app.submit("/parent".to_string());
        assert_eq!(app.session_id, root_id);
        assert_eq!(app.input.content(), "parent draft");

        // Inline image previews: `/image PATH`, clipboard paste and clicking a
        // preview to open the enlarged viewer.
        {
            let mut app = App::new(worker.clone());
            *app.images.borrow_mut() =
                ImageGallery::with_protocol(crate::image_preview::ImageProtocol::Kitty, (10, 20));
            app.assistant_width = 60;

            let path = directory.path().join("toy.png");
            image::RgbaImage::from_pixel(30, 20, image::Rgba([250, 178, 131, 255]))
                .save_with_format(&path, image::ImageFormat::Png)
                .expect("write test PNG");
            let image_index = app.messages.blocks().len();
            app.command(&format!("image {}", path.display()));
            assert_eq!(app.scene, Scene::Chat);
            assert_eq!(app.messages.blocks().len(), image_index + 1);
            let blocks = app.messages.blocks();
            let ContentBlock::Message { content, .. } = &blocks[image_index] else {
                panic!("expected a message preview block");
            };
            assert!(
                content
                    .lines
                    .iter()
                    .flat_map(|line| line.spans.iter())
                    .any(|span| span.content.starts_with(crate::image_preview::PLACEHOLDER)),
                "the block holds Kitty placeholder cells"
            );
            assert_eq!(
                app.markdown_images.borrow().get(&image_index).map(Vec::len),
                Some(1)
            );
            let pending = app.images.borrow_mut().take_pending();
            assert_eq!(pending.len(), 1);
            let sequence = String::from_utf8(pending[0].clone()).expect("ascii APC");
            assert!(sequence.contains("a=T,f=100,t=d,q=2,U=1"));

            // The clipboard path saves a unique PNG under the state images dir
            // and lays out another preview block.
            let image = ClipboardImage {
                width: 2,
                height: 2,
                rgba: [12u8, 34, 56, 255].repeat(4),
            };
            app.apply_pasted_image(Some(image));
            assert_eq!(app.messages.blocks().len(), image_index + 2);
            let pasted_index = image_index + 1;
            let pasted = app
                .markdown_images
                .borrow()
                .get(&pasted_index)
                .and_then(|images| images.first())
                .map(|image| image.path.clone())
                .expect("pasted image preview");
            assert!(pasted.exists());
            assert!(!app.images.borrow_mut().take_pending().is_empty());
            assert_eq!(
                app.markdown_images
                    .borrow()
                    .get(&pasted_index)
                    .map(|images| images[0].alt.as_str()),
                Some("pasted image")
            );

            // The Scheme bridge queues a path on the host; the UI drains it
            // into the same preview block on the next wake.
            app.worker.scheme().host.push_image_preview("toy.png");
            assert!(app.flush_scheme_image_previews());
            assert_eq!(app.messages.blocks().len(), image_index + 3);
            assert_eq!(
                app.markdown_images
                    .borrow()
                    .get(&(image_index + 2))
                    .and_then(|images| images.first())
                    .map(|image| image.path.clone()),
                Some(path.clone())
            );

            // Clicking opens an enlarged viewer that renders placeholder cells
            // and a close hint on the modal panel.
            app.image_viewer = Some(ImageViewer {
                path: path.clone(),
                alt: "toy".to_string(),
            });
            let prepared = app
                .prepare_image_viewer(Size::new(80, 24))
                .expect("viewer prepared");
            assert!(prepared.render.is_ok(), "viewer loads the image");
            let area = Rect::new(0, 0, 80, 24);
            let mut buf = Buffer::empty(area);
            app.render_image_viewer(area, &mut buf, &prepared);
            let mut screen = String::new();
            for y in 0..24 {
                for x in 0..80 {
                    if let Some(cell) = buf.cell((x, y)) {
                        screen.push_str(cell.symbol());
                    }
                }
                screen.push('\n');
            }
            assert!(
                screen.contains(crate::image_preview::PLACEHOLDER),
                "viewer draws placeholder cells"
            );
            assert!(
                screen.contains("toy · click or Esc to close"),
                "viewer shows alt text and close hint: {screen}"
            );
            app.image_viewer = None;
        }

        // The model argument popup shares the same worker: its scheme host is
        // process-wide, and a second worker in this test binary would fail.
        model_argument_scenarios(worker).await;
    }

    #[test]
    fn a_subagent_note_is_emitted_once_per_state_transition() {
        let mut notes = SubagentNotes::default();
        assert_eq!(
            notes.note("child-1", "review parser", "started").as_deref(),
            Some("subagent started: review parser")
        );
        // A replayed event for the same state is not a transition.
        assert_eq!(notes.note("child-1", "review parser", "started"), None);
        assert_eq!(
            notes
                .note("child-1", "review parser", "completed")
                .as_deref(),
            Some("subagent completed: review parser")
        );
        assert_eq!(notes.note("child-1", "review parser", "completed"), None);
        assert_eq!(
            notes.note("child-2", "write tests", "error").as_deref(),
            Some("subagent failed: write tests")
        );
        assert_eq!(
            notes.note("child-3", "probe", "cancelled").as_deref(),
            Some("subagent cancelled: probe")
        );
    }

    #[test]
    fn down_opens_the_overview_only_at_the_visual_end() {
        let state = TextInputState::default();
        let mut input = typed_input("hello");
        assert!(down_opens_overview(&mut input, &state, 40, false));
        assert!(
            !down_opens_overview(&mut input, &state, 40, true),
            "shell mode must keep Down as a no-op"
        );

        // Mid-text is a real cursor motion.
        input.set_content("hello", Position::new(0, 2));
        assert!(!down_opens_overview(&mut input, &state, 40, false));

        // The last visual line of a wrapped draft is the boundary.
        let mut wrapped = typed_input("one two three four");
        assert!(down_opens_overview(&mut wrapped, &state, 8, false));
        wrapped.set_content("one two three four", Position::new(0, 0));
        assert!(!down_opens_overview(&mut wrapped, &state, 8, false));

        // A multi-line draft opens only from the last line.
        let mut multi = TextField::new(Theme::default());
        multi.set_content("first\nsecond", Position::new(1, "second".chars().count()));
        assert!(down_opens_overview(&mut multi, &state, 40, false));
        multi.set_content("first\nsecond", Position::new(0, 5));
        assert!(!down_opens_overview(&mut multi, &state, 40, false));

        // An empty composer is the visual end and opens the empty-state panel.
        let mut empty = typed_input("");
        assert!(down_opens_overview(&mut empty, &state, 40, false));

        // Before the first draw the width is zero and Down must not open.
        assert!(!down_opens_overview(&mut empty, &state, 0, false));

        // A selection consumes Down normally.
        let mut selected = typed_input("hello");
        selected.set_selection(promptui_core::selection::Selection::new(
            Position::new(0, 1),
            Position::new(0, 4),
        ));
        assert!(!down_opens_overview(&mut selected, &state, 40, false));

        // History browsing owns Down (forward), even at the visual end.
        let mut browsing = typed_input("");
        let mut browsing_state = TextInputState::default();
        browsing_state.history.record("earlier prompt");
        let _ = browsing_state.handle(&mut browsing, Input::Up, 40);
        assert!(browsing_state.is_browsing());
        assert!(!down_opens_overview(
            &mut browsing,
            &browsing_state,
            40,
            false
        ));
    }

    #[test]
    fn the_overview_key_map_is_the_documented_one() {
        let key = |code, modifiers| KeyEvent::new(code, modifiers);
        let none = KeyModifiers::NONE;
        let control = KeyModifiers::CONTROL;
        assert_eq!(panel_key(key(KeyCode::Esc, none), false), PanelKey::Close);
        assert_eq!(
            panel_key(key(KeyCode::Esc, none), true),
            PanelKey::ClosePreview
        );
        assert_eq!(panel_key(key(KeyCode::Up, none), false), PanelKey::Previous);
        assert_eq!(panel_key(key(KeyCode::Down, none), false), PanelKey::Next);
        assert_eq!(
            panel_key(key(KeyCode::PageUp, none), false),
            PanelKey::PageUp
        );
        assert_eq!(
            panel_key(key(KeyCode::PageDown, none), false),
            PanelKey::PageDown
        );
        assert_eq!(panel_key(key(KeyCode::Enter, none), false), PanelKey::Open);
        assert_eq!(
            panel_key(key(KeyCode::Enter, none), true),
            PanelKey::Ignore,
            "Enter opens the preview; it does not switch"
        );
        assert_eq!(
            panel_key(key(KeyCode::Char('d'), control), false),
            PanelKey::Cancel
        );
        assert_eq!(
            panel_key(key(KeyCode::Char('a'), control), false),
            PanelKey::Filter
        );
        assert_eq!(
            panel_key(key(KeyCode::Char('c'), control), false),
            PanelKey::Close
        );
        assert_eq!(
            panel_key(key(KeyCode::Char('s'), none), true),
            PanelKey::Switch
        );
        assert_eq!(panel_key(key(KeyCode::Tab, none), true), PanelKey::Switch);
        assert_eq!(
            panel_key(key(KeyCode::Char('r'), none), true),
            PanelKey::Retry
        );
        assert_eq!(
            panel_key(key(KeyCode::Char('x'), none), false),
            PanelKey::Close,
            "a printable key closes the list instead of typing into a hidden buffer"
        );
        assert_eq!(
            panel_key(key(KeyCode::Char('x'), none), true),
            PanelKey::Ignore,
            "unknown printable keys are swallowed in the preview"
        );
    }
}
