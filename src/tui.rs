use std::{
    collections::VecDeque,
    io::{self, IsTerminal, Write},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use ansi_to_tui::IntoText;
use anyhow::Context;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Frame,
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};
use tracing_subscriber::fmt::writer::BoxMakeWriter;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    background::BackgroundEvent,
    input::Input,
    logging::LogLevel,
    model::{
        ExecutionReport, ExecutionStage, ModelRequestRecord, StreamEvent, TokenUsage,
        ToolCallRecord, ToolOutcome,
    },
    terminal::Terminal,
};

const MAX_SCROLLBACK: usize = 500;
const MAX_LOG_LINES: usize = 200;
const GENOME_LOGO: &str = include_str!("../assets/genome-logo.txt");
const GENOME_HERO: &str = include_str!("../assets/genome-hero.ansi");
const GENOME_HERO_COMPACT: &str = include_str!("../assets/genome-hero-compact.ansi");
const WORDMARK_LINES: [&str; 3] = [
    "░█▀▀░█▀▀░█▀█░█▀█░█▄█░█▀▀",
    "░█░█░█▀▀░█░█░█░█░█░█░█▀▀",
    "░▀▀▀░▀▀▀░▀░▀░▀▀▀░▀░▀░▀▀▀",
];

#[derive(Clone, Copy)]
enum LineKind {
    User,
    Assistant,
    System,
    Error,
    Log,
}

impl LineKind {
    fn color(self) -> Color {
        match self {
            Self::User => Color::Cyan,
            Self::Assistant => Color::Green,
            Self::System => Color::Yellow,
            Self::Error => Color::Red,
            Self::Log => Color::Gray,
        }
    }
}

struct DisplayLine {
    text: String,
    kind: LineKind,
}

#[derive(Clone)]
struct ApprovalPrompt {
    title: String,
    detail: String,
    decision: Option<bool>,
}

struct SharedState {
    status: String,
    logs: VecDeque<String>,
    suspended: bool,
    approval: Option<ApprovalPrompt>,
}

/// 在界面、审批器和日志线程之间共享的终端状态。
#[derive(Clone)]
pub struct TuiHandle {
    active: bool,
    state: Arc<Mutex<SharedState>>,
    approval_lock: Arc<Mutex<()>>,
    approval_signal: Arc<Condvar>,
    revision: Arc<AtomicUsize>,
}

impl TuiHandle {
    pub fn detect() -> Self {
        Self::new(io::stdout().is_terminal())
    }

    pub fn new(active: bool) -> Self {
        Self {
            active,
            state: Arc::new(Mutex::new(SharedState {
                status: "空闲".to_owned(),
                logs: VecDeque::new(),
                suspended: false,
                approval: None,
            })),
            approval_lock: Arc::new(Mutex::new(())),
            approval_signal: Arc::new(Condvar::new()),
            revision: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn set_status(&self, status: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.status = status.to_owned();
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn revision(&self) -> usize {
        self.revision.load(Ordering::SeqCst)
    }

    fn status(&self) -> String {
        self.state
            .lock()
            .map(|state| state.status.clone())
            .unwrap_or_else(|_| "状态不可用".to_owned())
    }

    fn set_suspended(&self, suspended: bool) {
        if let Ok(mut state) = self.state.lock() {
            state.suspended = suspended;
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn is_suspended(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.suspended)
            .unwrap_or(false)
    }

    fn push_log(&self, text: &str) {
        if let Ok(mut state) = self.state.lock() {
            for line in text.lines() {
                state.logs.push_back(line.to_owned());
            }
            while state.logs.len() > MAX_LOG_LINES {
                state.logs.pop_front();
            }
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// TTY 内在全屏界面等待审批；非 TTY 才执行普通行式输入回退。
    pub fn request_approval<F>(
        &self,
        status: &str,
        title: &str,
        detail: &str,
        plain_fallback: F,
    ) -> bool
    where
        F: FnOnce() -> bool,
    {
        if !self.active {
            return self.with_approval_terminal(status, plain_fallback);
        }

        let _approval = match self.approval_lock.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        {
            let Ok(mut state) = self.state.lock() else {
                return false;
            };
            state.status = status.to_owned();
            state.approval = Some(ApprovalPrompt {
                title: title.to_owned(),
                detail: detail.to_owned(),
                decision: None,
            });
            self.revision.fetch_add(1, Ordering::SeqCst);
        }

        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => return false,
        };
        loop {
            if let Some(approved) = state.approval.as_ref().and_then(|prompt| prompt.decision) {
                state.approval = None;
                state.status = "执行中".to_owned();
                drop(state);
                self.revision.fetch_add(1, Ordering::SeqCst);
                return approved;
            }

            state = match self.approval_signal.wait(state) {
                Ok(state) => state,
                Err(_) => return false,
            };
        }
    }

    fn approval_snapshot(&self) -> Option<ApprovalPrompt> {
        self.state.lock().ok()?.approval.clone()
    }

    fn approval_pending(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.approval.is_some())
    }

    fn resolve_approval(&self, approved: bool) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let Some(prompt) = state.approval.as_mut() else {
            return false;
        };
        if prompt.decision.is_some() {
            return false;
        }
        prompt.decision = Some(approved);
        drop(state);
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.approval_signal.notify_one();
        true
    }

    fn with_approval_terminal<F>(&self, status: &str, operation: F) -> bool
    where
        F: FnOnce() -> bool,
    {
        let _approval = match self.approval_lock.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        self.set_status(status);
        self.set_suspended(true);
        let approved = operation();
        self.set_suspended(false);
        self.set_status("执行中");
        approved
    }
}

struct UiLogWriter {
    handle: TuiHandle,
    buffer: Vec<u8>,
}

impl UiLogWriter {
    fn push_complete_lines(&mut self) {
        while let Some(newline) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let bytes = self.buffer.drain(..=newline).collect::<Vec<_>>();
            let text = String::from_utf8_lossy(&bytes);
            self.handle.push_log(text.trim_end_matches(['\r', '\n']));
        }
    }

    fn flush_buffer(&mut self) {
        self.push_complete_lines();
        if self.buffer.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.buffer).into_owned();
        self.buffer.clear();
        self.handle.push_log(text.trim_end());
    }
}

impl Write for UiLogWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.handle.active {
            self.buffer.extend_from_slice(buffer);
            self.push_complete_lines();
            Ok(buffer.len())
        } else {
            let mut stderr = io::stderr();
            let styled = stderr.is_terminal();
            if styled {
                stderr.write_all(b"\x1b[2m")?;
            }
            stderr.write_all(buffer)?;
            if styled {
                stderr.write_all(b"\x1b[0m")?;
            }
            Ok(buffer.len())
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.handle.active {
            self.push_complete_lines();
            Ok(())
        } else {
            io::stderr().flush()
        }
    }
}

impl Drop for UiLogWriter {
    fn drop(&mut self) {
        self.flush_buffer();
    }
}

/// 全屏模式将日志放进对话滚动区，非全屏模式保留原来的暗色 stderr。
pub fn log_writer(handle: TuiHandle) -> BoxMakeWriter {
    BoxMakeWriter::new(move || UiLogWriter {
        handle: handle.clone(),
        buffer: Vec::new(),
    })
}

#[derive(Default)]
struct EditState {
    chars: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    history_index: Option<usize>,
    draft: Vec<char>,
    preferred_column: Option<usize>,
    revision: u64,
}

impl EditState {
    fn text(&self) -> String {
        self.chars.iter().collect()
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
        self.history_index = None;
        self.draft.clear();
        self.preferred_column = None;
        self.changed();
    }

    fn set_text(&mut self, text: &str) {
        self.chars = text.chars().collect();
        self.cursor = self.chars.len();
        self.preferred_column = None;
        self.changed();
    }

    fn insert(&mut self, character: char) {
        self.chars.insert(self.cursor, character);
        self.cursor += 1;
        self.preferred_column = None;
        self.changed();
    }

    fn insert_str(&mut self, text: &str) {
        for character in normalize_paste(text).chars() {
            self.chars.insert(self.cursor, character);
            self.cursor += 1;
        }
        self.preferred_column = None;
        self.changed();
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
            self.preferred_column = None;
            self.changed();
        }
    }

    fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
            self.preferred_column = None;
            self.changed();
        }
    }

    fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
        self.preferred_column = None;
        self.changed();
    }

    fn move_right(&mut self) {
        if self.cursor < self.chars.len() {
            self.cursor += 1;
        }
        self.preferred_column = None;
        self.changed();
    }

    fn line_start(&self) -> usize {
        self.chars[..self.cursor]
            .iter()
            .rposition(|character| *character == '\n')
            .map(|index| index + 1)
            .unwrap_or(0)
    }

    fn line_end(&self) -> usize {
        self.chars[self.cursor..]
            .iter()
            .position(|character| *character == '\n')
            .map(|index| self.cursor + index)
            .unwrap_or(self.chars.len())
    }

    fn move_home(&mut self) {
        self.cursor = self.line_start();
        self.preferred_column = None;
        self.changed();
    }

    fn move_end(&mut self) {
        self.cursor = self.line_end();
        self.preferred_column = None;
        self.changed();
    }

    fn move_up(&mut self) -> bool {
        let line_start = self.line_start();
        if line_start == 0 {
            return false;
        }
        let previous_end = line_start - 1;
        let previous_start = self.chars[..previous_end]
            .iter()
            .rposition(|character| *character == '\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let current_column = chars_width(&self.chars[line_start..self.cursor]);
        let desired = *self.preferred_column.get_or_insert(current_column);
        self.cursor =
            previous_start + index_for_width(&self.chars[previous_start..previous_end], desired);
        self.changed();
        true
    }

    fn move_down(&mut self) -> bool {
        let line_start = self.line_start();
        let line_end = self.line_end();
        if line_end == self.chars.len() {
            return false;
        }
        let next_start = line_end + 1;
        let next_end = self.chars[next_start..]
            .iter()
            .position(|character| *character == '\n')
            .map(|index| next_start + index)
            .unwrap_or(self.chars.len());
        let current_column = chars_width(&self.chars[line_start..self.cursor]);
        let desired = *self.preferred_column.get_or_insert(current_column);
        self.cursor = next_start + index_for_width(&self.chars[next_start..next_end], desired);
        self.changed();
        true
    }

    fn previous(&mut self) {
        if self.history.is_empty() {
            return;
        }
        if self.history_index.is_none() {
            self.draft = self.chars.clone();
        }
        let index = self
            .history_index
            .unwrap_or(self.history.len())
            .saturating_sub(1);
        self.history_index = Some(index);
        let text = self.history[index].clone();
        self.set_text(&text);
    }

    fn next(&mut self) {
        let Some(index) = self.history_index else {
            return;
        };
        if index + 1 < self.history.len() {
            self.history_index = Some(index + 1);
            let text = self.history[index + 1].clone();
            self.set_text(&text);
        } else {
            self.chars = self.draft.clone();
            self.cursor = self.chars.len();
            self.history_index = None;
            self.draft.clear();
            self.preferred_column = None;
            self.changed();
        }
    }
}

#[derive(Default)]
struct ScrollState {
    /// 距离最新内容的显示行数；0 表示始终跟随底部。
    offset: usize,
    previous_width: Option<usize>,
    previous_rows: usize,
    revision: u64,
}

impl ScrollState {
    fn scroll_up(&mut self, amount: usize, total_rows: usize, body_height: usize) {
        let max_offset = total_rows.saturating_sub(body_height);
        self.offset = self.offset.saturating_add(amount).min(max_offset);
        self.revision = self.revision.wrapping_add(1);
    }

    fn scroll_down(&mut self, amount: usize) {
        self.offset = self.offset.saturating_sub(amount);
        self.revision = self.revision.wrapping_add(1);
    }

    fn page_up(&mut self, total_rows: usize, body_height: usize) {
        self.scroll_up(
            body_height.saturating_sub(1).max(1),
            total_rows,
            body_height,
        );
    }

    fn page_down(&mut self, body_height: usize) {
        self.scroll_down(body_height.saturating_sub(1).max(1));
    }

    /// 返回视口起点和最大滚动量，并在查看历史时固定原有内容。
    fn visible_start(
        &mut self,
        total_rows: usize,
        width: usize,
        body_height: usize,
    ) -> (usize, usize) {
        if self.previous_width == Some(width) && self.offset > 0 && total_rows > self.previous_rows
        {
            self.offset = self.offset.saturating_add(total_rows - self.previous_rows);
        }
        self.previous_width = Some(width);
        self.previous_rows = total_rows;

        let max_offset = total_rows.saturating_sub(body_height);
        self.offset = self.offset.min(max_offset);
        (max_offset - self.offset, max_offset)
    }
}

/// 主循环从输入层收到的一行输入或后台完成通知。
pub enum TuiInput {
    Line(String),
    ProposalDecision(bool),
    Background(BackgroundEvent),
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiControl {
    None,
    Cancel,
}

enum EditAction {
    None,
    Submit(String),
    ProposalDecision(bool),
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelKind {
    Commands,
    Queue,
    Logs,
}

struct PanelState {
    kind: PanelKind,
    selected: usize,
}

const COMMAND_ITEMS: &[(&str, &str)] = &[
    ("/status", "查看本轮模型与工具明细"),
    ("/status history", "查看历史执行报告"),
    ("/history", "查看当前会话消息"),
    ("/queue", "管理待提交输入"),
    ("/mouse", "切换鼠标捕获与原生选择复制"),
    ("/log", "打开终端日志级别菜单"),
    ("/skills", "查看 Skill 目录与热重载说明"),
    ("/notes", "查看讨论与笔记"),
    ("/sessions", "列出并切换 Session"),
    ("/new", "创建新 Session"),
    ("/wait", "等待后台任务完成"),
    ("/help", "查看命令与快捷键帮助"),
    ("/exit", "退出 genome-vr"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct RenderSnapshot {
    width: u16,
    height: u16,
    shared_revision: usize,
    edit_revision: u64,
    scroll_revision: u64,
    content_revision: u64,
    panel_revision: u64,
    background_count: usize,
    elapsed_seconds: u64,
    tool_calls_used: usize,
    model_elapsed_ms: Option<u64>,
    model_total_tokens: u64,
    queue_signature: (usize, Option<String>),
}

#[derive(Default)]
struct ModelMetrics {
    requests: usize,
    in_flight: bool,
    last_elapsed_ms: Option<u64>,
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    history: Vec<ModelRequestRecord>,
    current_measurement: Option<crate::model::RequestMeasurement>,
    current_attempts: u32,
    current_error_kind: Option<String>,
    current_stage: Option<ExecutionStage>,
    current_work_item_id: Option<String>,
    current_role: String,
}

/// 真实 TTY 的全屏呈现层，非 TTY 自动复用原有 Terminal。
pub struct Tui {
    plain: Terminal<io::Stdout>,
    ratatui_terminal: Option<ratatui::Terminal<CrosstermBackend<io::Stdout>>>,
    handle: TuiHandle,
    model: String,
    session: String,
    tool_count: usize,
    max_tool_calls: usize,
    tool_calls_used: usize,
    tool_history: Vec<ToolCallRecord>,
    context_chars: usize,
    turn_started: Option<Instant>,
    last_turn_elapsed: Duration,
    model_metrics: ModelMetrics,
    background_activity: Option<Arc<AtomicUsize>>,
    lines: VecDeque<DisplayLine>,
    current_text: String,
    agent_open: bool,
    streamed_text: bool,
    welcome_visible: bool,
    input: Input,
    edit: EditState,
    scroll: ScrollState,
    pending_submissions: VecDeque<String>,
    panel: Option<PanelState>,
    pending_proposal: Option<String>,
    mouse_capture: bool,
    terminal_log_level: LogLevel,
    content_revision: u64,
    panel_revision: u64,
    last_render: Option<RenderSnapshot>,
    last_render_time: Option<Instant>,
}

impl Tui {
    pub fn new(input: Input, handle: TuiHandle) -> anyhow::Result<Self> {
        if handle.active {
            execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)
                .context("无法进入全屏终端")?;
            if let Err(error) = enable_raw_mode() {
                let _ = execute!(
                    io::stdout(),
                    DisableBracketedPaste,
                    DisableMouseCapture,
                    LeaveAlternateScreen
                );
                return Err(error).context("无法启用终端原始模式");
            }
        }

        let history = input.entries();
        let ratatui_terminal = if handle.active {
            Some(
                ratatui::Terminal::new(CrosstermBackend::new(io::stdout()))
                    .context("无法创建 Ratatui 终端后端")?,
            )
        } else {
            None
        };
        Ok(Self {
            plain: Terminal::stdout(),
            ratatui_terminal,
            handle,
            model: "default".to_owned(),
            session: "default".to_owned(),
            tool_count: 0,
            max_tool_calls: 32,
            tool_calls_used: 0,
            tool_history: Vec::new(),
            context_chars: 0,
            turn_started: None,
            last_turn_elapsed: Duration::ZERO,
            model_metrics: ModelMetrics::default(),
            background_activity: None,
            lines: VecDeque::new(),
            current_text: String::new(),
            agent_open: false,
            streamed_text: false,
            welcome_visible: false,
            input,
            edit: EditState {
                history,
                ..EditState::default()
            },
            scroll: ScrollState::default(),
            pending_submissions: VecDeque::new(),
            panel: None,
            pending_proposal: None,
            mouse_capture: false,
            terminal_log_level: LogLevel::Debug,
            content_revision: 0,
            panel_revision: 0,
            last_render: None,
            last_render_time: None,
        })
    }

    fn mark_content_changed(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
    }

    pub fn show_welcome(&mut self) {
        let welcome = "Genome · 输入 /help 查看命令，F1 打开菜单";
        if self.handle.active {
            self.welcome_visible = true;
            self.mark_content_changed();
        } else {
            println!("{GENOME_LOGO}{welcome}");
        }
    }

    pub fn set_terminal_log_level(&mut self, level: LogLevel) {
        if self.terminal_log_level != level {
            self.terminal_log_level = level;
            self.panel_revision = self.panel_revision.wrapping_add(1);
        }
    }

    pub fn toggle_mouse_capture(&mut self) -> io::Result<bool> {
        self.mouse_capture = !self.mouse_capture;
        if self.handle.active {
            if self.mouse_capture {
                execute!(io::stdout(), EnableMouseCapture)?;
            } else {
                execute!(io::stdout(), DisableMouseCapture)?;
            }
        }
        self.panel_revision = self.panel_revision.wrapping_add(1);
        Ok(self.mouse_capture)
    }

    pub fn set_model(&mut self, model: &str) {
        self.model = model.to_owned();
        self.mark_content_changed();
    }

    pub fn set_session(&mut self, session: &str) {
        self.session = session.to_owned();
        self.mark_content_changed();
    }

    pub fn set_pending_proposal(&mut self, detail: Option<String>) {
        let detail = if self.handle.active { detail } else { None };
        if self.pending_proposal == detail {
            return;
        }
        self.pending_proposal = detail;
        self.panel_revision = self.panel_revision.wrapping_add(1);
        self.set_status(if self.pending_proposal.is_some() {
            "等待提案确认"
        } else {
            "空闲"
        });
    }

    pub fn set_tools(&mut self, count: usize, max_tool_calls: usize) {
        self.tool_count = count;
        self.max_tool_calls = max_tool_calls;
        self.mark_content_changed();
    }

    pub fn set_background_activity(&mut self, activity: Arc<AtomicUsize>) {
        self.background_activity = Some(activity);
    }

    pub fn set_context_chars(&mut self, chars: usize) {
        self.context_chars = chars;
        self.mark_content_changed();
    }

    pub fn set_status(&mut self, status: &str) {
        self.handle.set_status(status);
    }

    pub fn status_report(&self) -> String {
        let elapsed = self
            .turn_started
            .map(|started| started.elapsed())
            .unwrap_or(self.last_turn_elapsed);
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let background_count = self
            .background_activity
            .as_ref()
            .map(|count| count.load(Ordering::SeqCst))
            .unwrap_or(0);
        let pending = self
            .model_metrics
            .in_flight
            .then_some(self.model_metrics.requests);
        format!(
            "状态：{} · 本轮 {} · 后台 {}\n{}",
            self.handle.status(),
            tool_elapsed(elapsed_ms),
            background_count,
            self.format_execution_report_with_pending(&self.execution_report(), pending)
        )
    }

    pub fn format_execution_report(&self, report: &ExecutionReport) -> String {
        self.format_execution_report_with_pending(report, None)
    }

    fn format_execution_report_with_pending(
        &self,
        report: &ExecutionReport,
        pending: Option<usize>,
    ) -> String {
        let mut prompt_tokens = 0;
        let mut completion_tokens = 0;
        let mut total_tokens = 0;
        for record in &report.model_requests {
            if let Some(usage) = &record.usage {
                prompt_tokens += usage.prompt_tokens;
                completion_tokens += usage.completion_tokens;
                total_tokens += usage.total_tokens;
            }
        }
        let request_count = report.model_requests.len() + usize::from(pending.is_some());
        let source = match (&report.lane_id, &report.execution_id) {
            (Some(lane_id), Some(execution_id)) => {
                format!("Lane {lane_id} · 执行 {execution_id}\n")
            }
            (Some(lane_id), None) => format!("Lane {lane_id}\n"),
            _ => "主 Agent\n".to_owned(),
        };
        let mut output = format!(
            "{source}模型请求：{request_count} 次 · token {prompt_tokens}+{completion_tokens}={total_tokens}\n"
        );

        if report.model_requests.is_empty() && pending.is_none() {
            output.push_str("  （暂无模型请求记录）\n");
        } else {
            for record in &report.model_requests {
                output.push_str(&format!(
                    "  #{} {}",
                    record.index,
                    tool_elapsed(record.elapsed_ms)
                ));
                if let Some(usage) = &record.usage {
                    output.push_str(&format!(
                        " · prompt {} · completion {} · total {}",
                        usage.prompt_tokens, usage.completion_tokens, usage.total_tokens
                    ));
                } else {
                    output.push_str(" · 未返回 usage");
                }
                output.push('\n');
            }
            if let Some(index) = pending {
                output.push_str(&format!("  #{index} 请求中／尚未返回\n"));
            }
        }

        let tool_calls_used = report
            .tool_calls
            .last()
            .map(|record| record.used)
            .unwrap_or(0);
        output.push_str(&format!(
            "工具调用：{tool_calls_used}/{}",
            self.max_tool_calls
        ));
        if report.tool_calls.is_empty() {
            output.push_str("\n  （暂无工具调用记录）");
        } else {
            for record in &report.tool_calls {
                let outcome = match &record.outcome {
                    ToolOutcome::Succeeded => "成功",
                    ToolOutcome::Failed => "失败",
                    ToolOutcome::TimedOut => "超时",
                };
                output.push_str(&format!(
                    "\n  #{} {} · {} · {}",
                    record.used,
                    record.name,
                    outcome,
                    tool_elapsed(record.elapsed_ms)
                ));
            }
        }
        output
    }

    pub fn execution_report(&self) -> ExecutionReport {
        let elapsed = self
            .turn_started
            .map(|started| started.elapsed())
            .unwrap_or(self.last_turn_elapsed);
        ExecutionReport {
            elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            model_requests: self.model_metrics.history.clone(),
            tool_calls: self.tool_history.clone(),
            lane_id: None,
            execution_id: None,
            work_item_id: self.model_metrics.current_work_item_id.clone(),
            role: if self.model_metrics.current_role.is_empty() {
                "main".to_owned()
            } else {
                self.model_metrics.current_role.clone()
            },
            model: self.model.clone(),
        }
    }

    pub fn restore_execution_report(&mut self, report: ExecutionReport) {
        let mut metrics = ModelMetrics {
            requests: report.model_requests.len(),
            in_flight: false,
            last_elapsed_ms: report.model_requests.last().map(|record| record.elapsed_ms),
            ..ModelMetrics::default()
        };
        for record in &report.model_requests {
            if let Some(usage) = &record.usage {
                metrics.prompt_tokens += usage.prompt_tokens;
                metrics.completion_tokens += usage.completion_tokens;
                metrics.total_tokens += usage.total_tokens;
            }
        }
        metrics.history = report.model_requests;
        self.tool_calls_used = report
            .tool_calls
            .last()
            .map(|record| record.used)
            .unwrap_or(0);
        self.tool_history = report.tool_calls;
        self.model_metrics = metrics;
        self.last_turn_elapsed = Duration::from_millis(report.elapsed_ms);
        self.turn_started = None;
        self.set_status("空闲");
        self.mark_content_changed();
    }

    pub fn user_prompt_text(&self) -> String {
        if self.handle.active {
            "你> ".to_owned()
        } else {
            self.plain.user_prompt_text()
        }
    }

    pub fn begin_turn(&mut self) {
        self.plain.begin_turn();
        self.streamed_text = false;
        self.current_text.clear();
        self.tool_calls_used = 0;
        self.tool_history.clear();
        self.model_metrics = ModelMetrics::default();
        self.turn_started = Some(Instant::now());
        self.last_turn_elapsed = Duration::ZERO;
        self.set_status("路由中");
        self.mark_content_changed();
    }

    pub fn has_streamed_text(&self) -> bool {
        if self.handle.active {
            self.streamed_text
        } else {
            self.plain.has_streamed_text()
        }
    }

    pub fn agent_delta(&mut self, text: &str) -> io::Result<()> {
        if !self.handle.active {
            return self.plain.agent_delta(text);
        }

        if !self.agent_open {
            self.current_text = "助手> ".to_owned();
            self.agent_open = true;
        }
        self.current_text.push_str(text);
        self.streamed_text = true;
        self.set_status("流式回答中");
        self.mark_content_changed();
        self.draw()
    }

    pub fn agent_message(&mut self, text: &str) -> io::Result<()> {
        self.agent_delta(text)?;
        self.finish_agent_message()
    }

    pub fn finish_agent_message(&mut self) -> io::Result<()> {
        if !self.handle.active {
            return self.plain.finish_agent_message();
        }

        if self.agent_open {
            let text = std::mem::take(&mut self.current_text);
            self.push_output(&text, LineKind::Assistant);
            self.agent_open = false;
        }
        if self.turn_started.is_none() {
            self.set_status("空闲");
        }
        self.mark_content_changed();
        self.draw()
    }

    pub fn finish_turn(&mut self) -> io::Result<()> {
        if let Some(started) = self.turn_started.take() {
            self.last_turn_elapsed = started.elapsed();
        }
        self.set_status("空闲");
        self.finish_agent_message()
    }

    pub fn system_message(&mut self, text: &str) -> io::Result<()> {
        if !self.handle.active {
            println!("{text}");
            return Ok(());
        }
        self.push_output(text, LineKind::System);
        self.draw()
    }

    pub fn error_message(&mut self, text: &str) -> io::Result<()> {
        if !self.handle.active {
            eprintln!("{text}");
            return Ok(());
        }
        self.push_output(text, LineKind::Error);
        self.draw()
    }

    pub fn handle_event(&mut self, event: StreamEvent) -> io::Result<()> {
        match event {
            StreamEvent::Text(text) => self.agent_delta(&text),
            StreamEvent::Stage(stage) => {
                self.model_metrics.current_stage = Some(stage.clone());
                self.set_status(stage_label(stage));
                self.draw()
            }
            StreamEvent::ModelStarted => {
                self.model_metrics.requests += 1;
                self.model_metrics.in_flight = true;
                self.model_metrics.last_elapsed_ms = None;
                self.model_metrics.current_attempts = 0;
                self.model_metrics.current_measurement = None;
                self.model_metrics.current_error_kind = None;
                self.set_status("模型请求中");
                self.draw()
            }
            StreamEvent::ModelAttempt { attempt } => {
                self.model_metrics.current_attempts = attempt;
                Ok(())
            }
            StreamEvent::ModelMeasured { measurement } => {
                self.model_metrics.current_measurement = Some(measurement);
                Ok(())
            }
            StreamEvent::ModelFailed { error_kind } => {
                self.model_metrics.current_error_kind = Some(error_kind);
                Ok(())
            }
            StreamEvent::WorkItem { work_item_id, role } => {
                self.model_metrics.current_work_item_id = Some(work_item_id);
                self.model_metrics.current_role = role;
                Ok(())
            }
            StreamEvent::ModelFinished { elapsed_ms, usage } => {
                self.record_model_finished(elapsed_ms, usage);
                self.set_status(&format!("模型响应 {}", tool_elapsed(elapsed_ms)));
                self.draw()
            }
            StreamEvent::ToolStarted { name, used } => {
                self.tool_calls_used = used;
                self.set_status(&format!("工具 {name}"));
                self.draw()
            }
            StreamEvent::ToolFinished {
                name,
                used,
                elapsed_ms,
                outcome,
            } => {
                self.tool_calls_used = used;
                self.set_status(&tool_finished_label(&name, elapsed_ms, outcome.clone()));
                self.tool_history.push(ToolCallRecord {
                    name,
                    used,
                    elapsed_ms,
                    outcome,
                });
                self.draw()
            }
            StreamEvent::Finished => self.finish_agent_message(),
        }
    }

    fn record_model_finished(&mut self, elapsed_ms: u64, usage: Option<TokenUsage>) {
        self.model_metrics.in_flight = false;
        self.model_metrics.last_elapsed_ms = Some(elapsed_ms);
        self.model_metrics.history.push(ModelRequestRecord {
            index: self.model_metrics.requests,
            elapsed_ms,
            usage: usage.clone(),
            stage: self.model_metrics.current_stage.clone(),
            attempts: if self.model_metrics.current_attempts == 0 {
                1
            } else {
                self.model_metrics.current_attempts
            },
            measurement: self.model_metrics.current_measurement.clone(),
            error_kind: self.model_metrics.current_error_kind.clone(),
        });
        if let Some(usage) = usage {
            self.model_metrics.prompt_tokens += usage.prompt_tokens;
            self.model_metrics.completion_tokens += usage.completion_tokens;
            self.model_metrics.total_tokens += usage.total_tokens;
        }
    }

    pub fn handle_background_progress(&mut self, event: StreamEvent) -> io::Result<()> {
        match event {
            StreamEvent::Stage(stage) => {
                self.set_status(stage_label(stage));
                self.draw()
            }
            StreamEvent::ModelStarted => {
                self.set_status("后台模型请求中");
                self.draw()
            }
            StreamEvent::ModelFinished { elapsed_ms, .. } => {
                self.set_status(&format!("后台模型响应 {}", tool_elapsed(elapsed_ms)));
                self.draw()
            }
            StreamEvent::ToolStarted { name, .. } => {
                self.set_status(&format!("后台工具 {name}"));
                self.draw()
            }
            StreamEvent::ToolFinished {
                name,
                elapsed_ms,
                outcome,
                ..
            } => {
                self.set_status(&format!(
                    "后台 {}",
                    tool_finished_label(&name, elapsed_ms, outcome)
                ));
                self.draw()
            }
            StreamEvent::Text(_)
            | StreamEvent::Finished
            | StreamEvent::ModelAttempt { .. }
            | StreamEvent::ModelMeasured { .. }
            | StreamEvent::ModelFailed { .. }
            | StreamEvent::WorkItem { .. } => Ok(()),
        }
    }

    /// 主任务运行期间轮询视图事件，普通输入保留到下一次 read_line。
    pub fn poll_view_events(&mut self) -> io::Result<TuiControl> {
        if !self.handle.active || self.handle.is_suspended() {
            return Ok(TuiControl::None);
        }

        while event::poll(Duration::ZERO)? {
            let (control, _) = self.process_running_event(event::read()?)?;
            if control == TuiControl::Cancel {
                return Ok(control);
            }
        }

        // 后台审批和共享状态变化不依赖键盘事件；draw 内部会按快照跳过重绘。
        self.draw()?;
        Ok(TuiControl::None)
    }

    pub fn queue_command(&mut self, command: &str) -> io::Result<bool> {
        let command = command.trim();
        if command == "/mouse" {
            let enabled = self.toggle_mouse_capture()?;
            self.system_message(if enabled {
                "已启用鼠标捕获：滚轮浏览内容；再次执行 /mouse 可恢复原生选择复制。"
            } else {
                "已关闭鼠标捕获：可以使用终端原生鼠标选择，并用终端快捷键复制。"
            })?;
            return Ok(true);
        }
        if command == "/log" {
            let selected = LogLevel::ALL
                .iter()
                .position(|level| *level == self.terminal_log_level)
                .unwrap_or(0);
            self.panel = Some(PanelState {
                kind: PanelKind::Logs,
                selected,
            });
            self.panel_revision = self.panel_revision.wrapping_add(1);
            self.draw()?;
            return Ok(true);
        }
        if command == "/queue" {
            self.panel = Some(PanelState {
                kind: PanelKind::Queue,
                selected: 0,
            });
            self.panel_revision = self.panel_revision.wrapping_add(1);
            self.draw()?;
            return Ok(true);
        }
        if command == "/queue clear" {
            let removed = self.pending_submissions.len();
            self.pending_submissions.clear();
            self.system_message(&format!("已清空 {removed} 条待提交输入。"))?;
            return Ok(true);
        }
        if let Some(raw_index) = command.strip_prefix("/queue drop ") {
            let index = raw_index.trim().parse::<usize>();
            match index {
                Ok(index) if index > 0 && index <= self.pending_submissions.len() => {
                    let removed = self
                        .pending_submissions
                        .remove(index - 1)
                        .expect("已校验队列索引");
                    self.system_message(&format!(
                        "已删除第 {index} 条待提交输入：{}",
                        queue_preview(&removed, 80)
                    ))?;
                }
                _ => {
                    self.error_message("序号无效，请输入 /queue drop <有效序号>")?;
                }
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub fn queue_report(&self) -> String {
        if self.pending_submissions.is_empty() {
            return "输入队列为空。".to_owned();
        }
        let mut output = format!(
            "待提交输入：{} 条\n/queue drop <序号> 删除指定项，/queue clear 清空",
            self.pending_submissions.len()
        );
        for (index, text) in self.pending_submissions.iter().enumerate() {
            output.push_str(&format!("\n  #{} {}", index + 1, queue_preview(text, 100)));
        }
        output
    }

    fn queue_hint(&self) -> Option<String> {
        let next = self.pending_submissions.front()?;
        Some(format!(
            "队列 {} 条 · 下一条：{} · F4 管理",
            self.pending_submissions.len(),
            queue_preview(next, 24)
        ))
    }

    fn process_running_event(&mut self, event: Event) -> io::Result<(TuiControl, bool)> {
        if self.handle.approval_pending() {
            return match event {
                Event::Key(key)
                    if key.kind == KeyEventKind::Press
                        && key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    self.handle.resolve_approval(false);
                    Ok((TuiControl::Cancel, true))
                }
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    self.process_approval_key(key);
                    Ok((TuiControl::None, true))
                }
                Event::Resize(_, _) => Ok((TuiControl::None, true)),
                _ => Ok((TuiControl::None, false)),
            };
        }

        match event {
            Event::Key(key)
                if key.kind == KeyEventKind::Press
                    && key.code == KeyCode::Char('c')
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                Ok((TuiControl::Cancel, false))
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                if let EditAction::Submit(text) = self.process_edit_key(key)
                    && !self.queue_command(&text)?
                {
                    self.pending_submissions.push_back(text);
                }
                Ok((TuiControl::None, true))
            }
            Event::Paste(text) => {
                self.edit.insert_str(&text);
                Ok((TuiControl::None, true))
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => {
                    self.scroll_up_lines(3);
                    Ok((TuiControl::None, true))
                }
                MouseEventKind::ScrollDown => {
                    self.scroll_down_lines(3);
                    Ok((TuiControl::None, true))
                }
                _ => Ok((TuiControl::None, false)),
            },
            Event::Resize(_, _) => Ok((TuiControl::None, true)),
            _ => Ok((TuiControl::None, false)),
        }
    }

    fn process_approval_key(&mut self, key: crossterm::event::KeyEvent) {
        let decision = match key.code {
            KeyCode::Char('y' | 'Y')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                Some(true)
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => Some(false),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(false),
            _ => None,
        };
        if let Some(approved) = decision {
            self.handle.resolve_approval(approved);
        }
    }

    fn process_proposal_key(&mut self, key: crossterm::event::KeyEvent) -> EditAction {
        let no_command_modifier = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let decision = match key.code {
            KeyCode::Char('y' | 'Y') if no_command_modifier => Some(true),
            KeyCode::Char('n' | 'N') if no_command_modifier => Some(false),
            _ => None,
        };
        if let Some(approved) = decision {
            self.pending_proposal = None;
            self.panel_revision = self.panel_revision.wrapping_add(1);
            return EditAction::ProposalDecision(approved);
        }

        if matches!(key.code, KeyCode::Char('d' | 'D') | KeyCode::Esc) && no_command_modifier {
            self.pending_proposal = None;
            self.panel_revision = self.panel_revision.wrapping_add(1);
            self.set_status("空闲");
        }
        EditAction::None
    }

    fn toggle_panel(&mut self, kind: PanelKind) {
        if self.panel.as_ref().is_some_and(|panel| panel.kind == kind) {
            self.panel = None;
        } else {
            self.panel = Some(PanelState { kind, selected: 0 });
        }
        self.panel_revision = self.panel_revision.wrapping_add(1);
    }

    fn process_panel_key(&mut self, key: crossterm::event::KeyEvent) -> EditAction {
        self.panel_revision = self.panel_revision.wrapping_add(1);
        let Some(panel) = self.panel.as_mut() else {
            return EditAction::None;
        };
        match panel.kind {
            PanelKind::Commands => match key.code {
                KeyCode::Up => {
                    panel.selected = panel.selected.saturating_sub(1);
                    EditAction::None
                }
                KeyCode::Down => {
                    panel.selected = (panel.selected + 1).min(COMMAND_ITEMS.len() - 1);
                    EditAction::None
                }
                KeyCode::Enter => {
                    let command = COMMAND_ITEMS[panel.selected].0.to_owned();
                    self.panel = None;
                    EditAction::Submit(command)
                }
                KeyCode::Esc => {
                    self.panel = None;
                    EditAction::None
                }
                _ => EditAction::None,
            },
            PanelKind::Queue => {
                let count = self.pending_submissions.len();
                match key.code {
                    KeyCode::Up => {
                        panel.selected = panel.selected.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        if count > 0 {
                            panel.selected = (panel.selected + 1).min(count - 1);
                        }
                    }
                    KeyCode::Delete | KeyCode::Backspace => {
                        if count > 0 {
                            self.pending_submissions.remove(panel.selected);
                            panel.selected = panel
                                .selected
                                .min(self.pending_submissions.len().saturating_sub(1));
                        }
                    }
                    KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.pending_submissions.clear();
                        panel.selected = 0;
                    }
                    KeyCode::Enter | KeyCode::Esc => {
                        self.panel = None;
                    }
                    _ => {}
                }
                EditAction::None
            }
            PanelKind::Logs => match key.code {
                KeyCode::Up => {
                    panel.selected = panel.selected.saturating_sub(1);
                    EditAction::None
                }
                KeyCode::Down => {
                    panel.selected = (panel.selected + 1).min(LogLevel::ALL.len() - 1);
                    EditAction::None
                }
                KeyCode::Enter => {
                    let level = LogLevel::ALL[panel.selected];
                    self.panel = None;
                    EditAction::Submit(format!("/log terminal {}", level.as_str()))
                }
                KeyCode::Esc => {
                    self.panel = None;
                    EditAction::None
                }
                _ => EditAction::None,
            },
        }
    }

    fn process_edit_key(&mut self, key: crossterm::event::KeyEvent) -> EditAction {
        if key.kind != KeyEventKind::Press {
            return EditAction::None;
        }
        if self.welcome_visible {
            self.welcome_visible = false;
            self.mark_content_changed();
        }
        if self.handle.approval_pending() {
            self.process_approval_key(key);
            return EditAction::None;
        }
        if self.pending_proposal.is_some() {
            return self.process_proposal_key(key);
        }
        match key.code {
            KeyCode::F(1) => {
                self.toggle_panel(PanelKind::Commands);
                return EditAction::None;
            }
            KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.toggle_panel(PanelKind::Commands);
                return EditAction::None;
            }
            KeyCode::F(3) if self.panel.is_none() => {
                return EditAction::Submit("/mouse".to_owned());
            }
            KeyCode::F(5) if self.panel.is_none() => {
                return EditAction::Submit("/log".to_owned());
            }
            KeyCode::F(4) => {
                self.toggle_panel(PanelKind::Queue);
                return EditAction::None;
            }
            KeyCode::Char('q') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.toggle_panel(PanelKind::Queue);
                return EditAction::None;
            }
            KeyCode::F(2) if self.panel.is_none() => {
                return EditAction::Submit("/status".to_owned());
            }
            _ => {}
        }
        if self.panel.is_some() {
            return self.process_panel_key(key);
        }
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => EditAction::Exit,
            KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.edit.insert('\n');
                EditAction::None
            }
            KeyCode::Char('d')
                if key.modifiers.contains(KeyModifiers::CONTROL) && self.edit.chars.is_empty() =>
            {
                EditAction::Exit
            }
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.edit.insert('\n');
                EditAction::None
            }
            KeyCode::Enter => {
                let text = self.edit.text();
                self.edit.clear();
                EditAction::Submit(text)
            }
            KeyCode::Backspace => {
                self.edit.backspace();
                EditAction::None
            }
            KeyCode::Delete => {
                self.edit.delete();
                EditAction::None
            }
            KeyCode::Left => {
                self.edit.move_left();
                EditAction::None
            }
            KeyCode::Right => {
                self.edit.move_right();
                EditAction::None
            }
            KeyCode::Home => {
                self.edit.move_home();
                EditAction::None
            }
            KeyCode::End => {
                self.edit.move_end();
                EditAction::None
            }
            KeyCode::Up => {
                if !self.edit.move_up() {
                    self.edit.previous();
                }
                EditAction::None
            }
            KeyCode::Down => {
                if !self.edit.move_down() {
                    self.edit.next();
                }
                EditAction::None
            }
            KeyCode::PageUp => {
                self.page_up();
                EditAction::None
            }
            KeyCode::PageDown => {
                self.page_down();
                EditAction::None
            }
            KeyCode::Esc => EditAction::Exit,
            KeyCode::Char('\n') => {
                self.edit.insert('\n');
                EditAction::None
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !character.is_control() =>
            {
                self.edit.insert(character);
                EditAction::None
            }
            _ => EditAction::None,
        }
    }

    fn submit_text(&mut self, text: String) -> anyhow::Result<TuiInput> {
        if !text.trim().is_empty() {
            self.input.record(&text)?;
            if self.edit.history.last() != Some(&text) {
                self.edit.history.push(text.clone());
            }
        }
        self.push_output(&format!("你> {text}"), LineKind::User);
        Ok(TuiInput::Line(text))
    }

    /// 在输入编辑期间也处理后台完成事件，避免后台结果等待用户回车。
    pub fn read_line(
        &mut self,
        prompt: &str,
        background_events: &mut tokio::sync::mpsc::UnboundedReceiver<BackgroundEvent>,
    ) -> anyhow::Result<TuiInput> {
        if !self.handle.active {
            return Ok(match self.input.read_line(prompt)? {
                Some(line) => TuiInput::Line(line),
                None => TuiInput::Exit,
            });
        }

        if let Some(text) = self.pending_submissions.pop_front() {
            return self.submit_text(text);
        }

        loop {
            self.draw()?;

            if let Ok(event) = background_events.try_recv() {
                return Ok(TuiInput::Background(event));
            }

            let next_event = if event::poll(Duration::from_millis(50))? {
                Some(event::read()?)
            } else {
                None
            };
            let Some(event) = next_event else {
                continue;
            };
            let key = match event {
                Event::Key(key) => key,
                Event::Paste(text) => {
                    self.edit.insert_str(&text);
                    continue;
                }
                Event::Mouse(mouse) => {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => self.scroll_up_lines(3),
                        MouseEventKind::ScrollDown => self.scroll_down_lines(3),
                        _ => {}
                    }
                    continue;
                }
                _ => continue,
            };

            match self.process_edit_key(key) {
                EditAction::Submit(text) => return self.submit_text(text),
                EditAction::ProposalDecision(approved) => {
                    let action = if approved {
                        "确认执行提案"
                    } else {
                        "取消提案"
                    };
                    self.push_output(&format!("你> [{action}]"), LineKind::User);
                    return Ok(TuiInput::ProposalDecision(approved));
                }
                EditAction::Exit => return Ok(TuiInput::Exit),
                EditAction::None => {}
            }
        }
    }

    fn current_body_height(&self, height: u16) -> usize {
        let height = height.max(8);
        let max_input_rows = ((height as usize) / 3).clamp(1, 5);
        let input_lines = self
            .edit
            .chars
            .iter()
            .filter(|character| **character == '\n')
            .count()
            + 1;
        height.saturating_sub(input_lines.min(max_input_rows) as u16 + 4) as usize
    }

    fn page_up(&mut self) {
        let (width, height) = crossterm::terminal::size().unwrap_or((80, 24));
        let body_height = self.current_body_height(height);
        let total_rows = self.rendered_rows(width.max(20) as usize).len();
        self.scroll.page_up(total_rows, body_height);
    }

    fn page_down(&mut self) {
        let (_, height) = crossterm::terminal::size().unwrap_or((80, 24));
        let body_height = self.current_body_height(height);
        self.scroll.page_down(body_height);
    }

    fn scroll_up_lines(&mut self, amount: usize) {
        let (width, height) = crossterm::terminal::size().unwrap_or((80, 24));
        let body_height = self.current_body_height(height);
        let total_rows = self.rendered_rows(width.max(20) as usize).len();
        self.scroll.scroll_up(amount, total_rows, body_height);
    }

    fn scroll_down_lines(&mut self, amount: usize) {
        self.scroll.scroll_down(amount);
    }

    fn push_output(&mut self, text: &str, kind: LineKind) {
        for line in text.lines() {
            self.lines.push_back(DisplayLine {
                text: line.to_owned(),
                kind,
            });
        }
        if text.is_empty() || text.ends_with('\n') {
            self.lines.push_back(DisplayLine {
                text: String::new(),
                kind,
            });
        }
        while self.lines.len() > MAX_SCROLLBACK {
            self.lines.pop_front();
        }
        self.mark_content_changed();
    }

    fn rendered_rows(&self, width: usize) -> Vec<(String, LineKind)> {
        let mut rows = Vec::new();
        for line in &self.lines {
            rows.extend(
                wrap_text(&line.text, width)
                    .into_iter()
                    .map(|text| (text, line.kind)),
            );
        }
        if self.agent_open {
            rows.extend(
                wrap_text(&self.current_text, width)
                    .into_iter()
                    .map(|text| (text, LineKind::Assistant)),
            );
        }
        rows
    }

    fn render_snapshot(&self, width: u16, height: u16) -> RenderSnapshot {
        let elapsed = self
            .turn_started
            .map(|started| started.elapsed())
            .unwrap_or(self.last_turn_elapsed);
        RenderSnapshot {
            width,
            height,
            shared_revision: self.handle.revision(),
            edit_revision: self.edit.revision,
            scroll_revision: self.scroll.revision,
            content_revision: self.content_revision,
            panel_revision: self.panel_revision,
            background_count: self
                .background_activity
                .as_ref()
                .map(|count| count.load(Ordering::SeqCst))
                .unwrap_or(0),
            elapsed_seconds: elapsed.as_secs(),
            tool_calls_used: self.tool_calls_used,
            model_elapsed_ms: self.model_metrics.last_elapsed_ms,
            model_total_tokens: self.model_metrics.total_tokens,
            queue_signature: (
                self.pending_submissions.len(),
                self.pending_submissions.front().cloned(),
            ),
        }
    }

    fn render_panel(&self, frame: &mut Frame<'_>) {
        let Some(panel) = &self.panel else {
            return;
        };
        let area = frame.area();
        let max_items = (area.height as usize).saturating_sub(10).clamp(1, 10);
        let start = panel.selected.saturating_sub(max_items - 1);
        let mut lines = Vec::new();
        let title = match panel.kind {
            PanelKind::Commands => {
                for (index, (command, description)) in
                    COMMAND_ITEMS.iter().enumerate().skip(start).take(max_items)
                {
                    lines.push(selected_line(
                        format!(
                            "{} {command} · {description}",
                            if index == panel.selected { "›" } else { " " }
                        ),
                        index == panel.selected,
                    ));
                }
                "命令面板 · F1/Ctrl+P 关闭"
            }
            PanelKind::Queue => {
                if self.pending_submissions.is_empty() {
                    lines.push(Line::from("  （输入队列为空）"));
                } else {
                    for (index, text) in self
                        .pending_submissions
                        .iter()
                        .enumerate()
                        .skip(start)
                        .take(max_items)
                    {
                        lines.push(selected_line(
                            format!(
                                "{} #{} {}",
                                if index == panel.selected { "›" } else { " " },
                                index + 1,
                                queue_preview(text, 44)
                            ),
                            index == panel.selected,
                        ));
                    }
                }
                "输入队列 · F4/Ctrl+Q 关闭"
            }
            PanelKind::Logs => {
                for (index, level) in LogLevel::ALL.iter().enumerate().skip(start).take(max_items) {
                    let description = match level {
                        LogLevel::Off => "关闭终端日志",
                        LogLevel::Error => "仅显示错误",
                        LogLevel::Warn => "警告及以上",
                        LogLevel::Info => "常规运行信息",
                        LogLevel::Debug => "包含模型请求、返回与思考",
                        LogLevel::Trace => "最详细的协议跟踪",
                    };
                    lines.push(selected_line(
                        format!(
                            "{} {}{} · {description}",
                            if index == panel.selected { "›" } else { " " },
                            level.as_str().to_ascii_uppercase(),
                            if *level == self.terminal_log_level {
                                "（当前）"
                            } else {
                                ""
                            }
                        ),
                        index == panel.selected,
                    ));
                }
                "终端日志级别 · /log file <级别> 调整文件"
            }
        };
        lines.push(Line::from(Span::styled(
            "↑↓ 选择 · Enter 应用 · Esc 关闭",
            Style::default().fg(Color::Yellow),
        )));
        render_modal_lines(frame, title, lines);
    }

    fn render_approval(&self, frame: &mut Frame<'_>) {
        let Some(prompt) = self.handle.approval_snapshot() else {
            return;
        };
        self.render_modal(
            frame,
            &prompt.title,
            &prompt.detail,
            "Y 批准 · N / Esc 拒绝",
        );
    }

    fn render_proposal(&self, frame: &mut Frame<'_>) {
        if self.handle.approval_pending() {
            return;
        }
        let Some(detail) = &self.pending_proposal else {
            return;
        };
        self.render_modal(
            frame,
            "Agent 执行提案",
            detail,
            "Y 确认执行 · N 取消 · D / Esc 讨论",
        );
    }

    fn render_modal(&self, frame: &mut Frame<'_>, title: &str, detail: &str, footer: &str) {
        let area = frame.area();
        let inner_width = area.width.min(76).saturating_sub(2) as usize;
        let detail_lines = detail
            .lines()
            .flat_map(|line| wrap_text(line, inner_width))
            .collect::<Vec<_>>();
        let max_detail_rows = (area.height as usize).saturating_sub(9).clamp(1, 12);
        let hidden_rows = detail_lines.len().saturating_sub(max_detail_rows);
        let mut lines = detail_lines
            .iter()
            .take(max_detail_rows)
            .map(|line| Line::from(line.clone()))
            .collect::<Vec<_>>();
        if hidden_rows > 0 {
            lines.push(Line::from(format!("… 其余 {hidden_rows} 行未显示")));
        }
        lines.push(Line::from(Span::styled(
            footer.to_owned(),
            Style::default().fg(Color::Yellow),
        )));
        render_modal_lines(frame, title, lines);
    }

    fn draw(&mut self) -> io::Result<()> {
        if !self.handle.active || self.handle.is_suspended() {
            return Ok(());
        }

        if !self.welcome_visible {
            let pending_logs = if let Ok(mut state) = self.handle.state.lock() {
                state.logs.drain(..).collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            for log in pending_logs {
                self.push_output(&log, LineKind::Log);
            }
        }

        let (width, height) = crossterm::terminal::size().unwrap_or((80, 24));
        let snapshot = self.render_snapshot(width, height);
        if self.last_render.as_ref() == Some(&snapshot) {
            return Ok(());
        }
        if self
            .last_render_time
            .is_some_and(|time| time.elapsed() < Duration::from_millis(16))
        {
            return Ok(());
        }
        let full_clear = self
            .last_render
            .as_ref()
            .is_none_or(|previous| previous.width != width || previous.height != height);
        self.last_render = Some(snapshot);
        self.last_render_time = Some(Instant::now());

        if full_clear {
            self.ratatui_terminal
                .as_mut()
                .expect("全屏模式已初始化 Ratatui 终端后端")
                .clear()?;
        }
        let text_width = width as usize;
        let max_input_rows = ((height as usize) / 3).clamp(1, 5);
        let input_height = multiline_input_view(
            &self.edit.chars,
            self.edit.cursor,
            text_width,
            max_input_rows,
        )
        .rows
        .len() as u16;
        let body_height = height.saturating_sub(input_height + 4) as usize;
        let (start, max_offset) = if self.welcome_visible {
            (0, 0)
        } else {
            self.scroll.visible_start(
                self.rendered_rows(text_width).len(),
                text_width,
                body_height,
            )
        };
        let mut terminal = std::mem::replace(
            self.ratatui_terminal
                .as_mut()
                .expect("全屏模式已初始化 Ratatui 终端后端"),
            ratatui::Terminal::new(CrosstermBackend::new(io::stdout()))?,
        );
        let result = terminal
            .draw(|frame| self.render_frame(frame, start, max_offset))
            .map(|_| ());
        self.ratatui_terminal = Some(terminal);
        result?;
        Ok(())
    }

    fn render_frame(&self, frame: &mut Frame<'_>, start: usize, max_offset: usize) {
        let area = frame.area();
        let text_width = area.width as usize;
        let max_input_rows = ((area.height as usize) / 3).clamp(1, 5);
        let input = multiline_input_view(
            &self.edit.chars,
            self.edit.cursor,
            text_width,
            max_input_rows,
        );
        let input_height = input.rows.len() as u16;
        let chunks = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(input_height),
        ])
        .split(area);
        let rows = self.rendered_rows(text_width);

        let header = Paragraph::new(format!(
            "Genome · {} · {} · {} 个工具",
            self.model, self.session, self.tool_count
        ))
        .style(Style::default().fg(Color::Cyan));
        frame.render_widget(header, chunks[0]);

        if self.welcome_visible {
            self.render_welcome(frame, chunks[1]);
        } else {
            let lines = rows
                .iter()
                .skip(start)
                .map(|(text, kind)| {
                    Line::from(Span::styled(
                        text.clone(),
                        Style::default().fg(kind.color()),
                    ))
                })
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), chunks[1]);
        }

        let elapsed = self
            .turn_started
            .map(|started| started.elapsed())
            .unwrap_or(self.last_turn_elapsed);
        let background_count = self
            .background_activity
            .as_ref()
            .map(|count| count.load(Ordering::SeqCst))
            .unwrap_or(0);
        let model_elapsed = self
            .model_metrics
            .last_elapsed_ms
            .map(tool_elapsed)
            .unwrap_or_else(|| "—".to_owned());
        let status = format!(
            "{} · 本轮 {}s · 模型 {} · tok {} · 工具 {}/{} · 后台 {} · ctx {} · 日志 {}",
            self.handle.status(),
            elapsed.as_secs(),
            model_elapsed,
            self.model_metrics.total_tokens,
            self.tool_calls_used,
            self.max_tool_calls,
            background_count,
            self.context_chars,
            self.terminal_log_level.as_str().to_ascii_uppercase()
        );
        let navigation = if let Some(queue_hint) = self.queue_hint() {
            queue_hint
        } else if self.scroll.offset > 0 {
            format!(
                "滚轮/PgDn 向下 · 已向上滚动 {}/{} 行",
                self.scroll.offset, max_offset
            )
        } else if input.total_rows > input.rows.len() {
            format!("输入共 {} 行 · Alt+Enter 换行", input.total_rows)
        } else {
            "F1 命令 · F3 鼠标 · F5 日志 · Alt+Enter 换行".to_owned()
        };
        frame.render_widget(
            Paragraph::new("─".repeat(area.width as usize))
                .style(Style::default().fg(Color::DarkGray)),
            chunks[2],
        );
        frame.render_widget(
            Paragraph::new(format!("─ {navigation}")).style(Style::default().fg(Color::Gray)),
            chunks[3],
        );
        frame.render_widget(
            Paragraph::new(status).style(Style::default().fg(Color::White)),
            chunks[4],
        );
        frame.render_widget(
            Paragraph::new(input.rows.join("\n")).style(Style::default().fg(Color::Cyan)),
            chunks[5],
        );

        self.render_panel(frame);
        self.render_proposal(frame);
        self.render_approval(frame);
        let cursor_column = input.cursor_column.min(text_width.saturating_sub(1));
        frame.set_cursor_position((
            chunks[5].x + cursor_column as u16,
            chunks[5].y + input.cursor_row as u16,
        ));
    }

    fn render_welcome(&self, frame: &mut Frame<'_>, area: Rect) {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Rgb(18, 115, 165)))
            .title(Line::from(vec![
                Span::raw(" 🧬 "),
                Span::styled(
                    "GENOME CLI ",
                    Style::default()
                        .fg(Color::Rgb(0, 255, 245))
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let compact = inner.width < 45 || inner.height < 26;
        let (hero, hero_width, hero_height) = if compact {
            (GENOME_HERO_COMPACT, 24, 9)
        } else {
            (GENOME_HERO, 45, 19)
        };
        let show_wordmark = inner.height >= if compact { 16 } else { 26 };
        let spacing = if show_wordmark { 1 } else { 0 };
        let chunks = Layout::vertical([
            Constraint::Length(spacing),
            Constraint::Length(hero_height),
            Constraint::Length(spacing),
            Constraint::Length(if show_wordmark { 3 } else { 0 }),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

        frame.render_widget(
            Paragraph::new(ansi_lines(hero)).alignment(Alignment::Center),
            centered_rect(chunks[1], hero_width, chunks[1].height),
        );
        frame.render_widget(
            Paragraph::new(gradient_lines(WORDMARK_LINES.iter().copied()))
                .alignment(Alignment::Center),
            centered_rect(chunks[3], 24, 3),
        );
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    "Genomic Sequence & Structural Engine",
                    Style::default().fg(Color::Rgb(125, 211, 252)),
                ),
                Span::styled("  •  ", Style::default().fg(Color::Rgb(45, 95, 125))),
                Span::styled(
                    concat!("v", env!("CARGO_PKG_VERSION")),
                    Style::default()
                        .fg(Color::Rgb(0, 255, 245))
                        .add_modifier(Modifier::BOLD),
                ),
            ]))
            .alignment(Alignment::Center),
            chunks[4],
        );
        frame.render_widget(
            Paragraph::new("F1 命令 · /help 帮助 · 按任意键开始")
                .style(Style::default().fg(Color::Gray))
                .alignment(Alignment::Center),
            chunks[5],
        );
    }
}

fn selected_line(text: String, selected: bool) -> Line<'static> {
    Line::from(Span::styled(
        text,
        Style::default().fg(if selected {
            Color::Yellow
        } else {
            Color::White
        }),
    ))
}

fn render_modal_lines(frame: &mut Frame<'_>, title: &str, lines: Vec<Line<'static>>) {
    let area = frame.area();
    let width = area.width.min(76);
    let height = (lines.len() as u16 + 2).min(area.height);
    let modal = centered_rect(area, width, height);
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .title(title.to_owned())
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(Color::Yellow)),
            )
            .wrap(Wrap { trim: false }),
        modal,
    );
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let horizontal = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(width.min(area.width)),
        Constraint::Fill(1),
    ])
    .split(area);
    Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(height.min(area.height)),
        Constraint::Fill(1),
    ])
    .split(horizontal[1])[1]
}

fn ansi_lines(source: &'static str) -> Vec<Line<'static>> {
    source
        .into_text()
        .expect("内嵌 Chafa 标志必须包含有效的 ANSI 序列")
        .lines
}

fn gradient_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<Line<'static>> {
    let start = (0_u8, 255_u8, 245_u8);
    let end = (18_u8, 115_u8, 165_u8);
    lines
        .into_iter()
        .map(|line| {
            let characters = line.chars().collect::<Vec<_>>();
            let total = characters.len().max(1);
            let spans = characters
                .into_iter()
                .enumerate()
                .map(|(index, character)| {
                    if character == ' ' {
                        return Span::raw(" ");
                    }
                    let t = index as f32 / (total - 1).max(1) as f32;
                    let channel =
                        |from: u8, to: u8| (from as f32 + (to as f32 - from as f32) * t) as u8;
                    let mut red = channel(start.0, end.0);
                    let mut green = channel(start.1, end.1);
                    let mut blue = channel(start.2, end.2);
                    if character == '░' {
                        red = (red as f32 * 0.35) as u8;
                        green = (green as f32 * 0.35) as u8;
                        blue = (blue as f32 * 0.35) as u8;
                    }
                    Span::styled(
                        character.to_string(),
                        Style::default()
                            .fg(Color::Rgb(red, green, blue))
                            .add_modifier(Modifier::BOLD),
                    )
                })
                .collect::<Vec<_>>();
            Line::from(spans)
        })
        .collect()
}

impl Drop for Tui {
    fn drop(&mut self) {
        self.handle.resolve_approval(false);
        if self.handle.active {
            let _ = disable_raw_mode();
            let _ = execute!(
                io::stdout(),
                DisableBracketedPaste,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
        }
    }
}

fn queue_preview(text: &str, max_chars: usize) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= max_chars {
        return normalized;
    }
    if max_chars <= 1 {
        return "…".chars().take(max_chars).collect();
    }
    format!(
        "{}…",
        normalized.chars().take(max_chars - 1).collect::<String>()
    )
}

fn stage_label(stage: ExecutionStage) -> &'static str {
    match stage {
        ExecutionStage::Routing => "路由中",
        ExecutionStage::Confirming => "确认意图中",
        ExecutionStage::Discussing => "讨论中",
        ExecutionStage::Responding => "准备回答",
        ExecutionStage::Planning => "垂直切片规划中",
        ExecutionStage::Working => "Lane 执行中",
        ExecutionStage::Verifying => "验收中",
        ExecutionStage::Model => "模型推理中",
        ExecutionStage::WaitingConfirmation => "等待确认",
    }
}

fn tool_finished_label(name: &str, elapsed_ms: u64, outcome: ToolOutcome) -> String {
    let outcome = match outcome {
        ToolOutcome::Succeeded => "成功",
        ToolOutcome::Failed => "失败",
        ToolOutcome::TimedOut => "超时",
    };
    format!("{name} {outcome} · {}", tool_elapsed(elapsed_ms))
}

fn tool_elapsed(elapsed_ms: u64) -> String {
    if elapsed_ms < 1_000 {
        format!("{elapsed_ms}ms")
    } else {
        format!("{:.1}s", elapsed_ms as f64 / 1_000.0)
    }
}

#[cfg(test)]
fn fit(text: &str, width: u16) -> String {
    let width = width as usize;
    if UnicodeWidthStr::width(text) <= width {
        return text.to_owned();
    }
    if width <= 1 {
        return "…".chars().take(width).collect();
    }

    let mut result = String::new();
    let mut used = 0;
    for character in text.chars() {
        let character_width = UnicodeWidthChar::width(character).unwrap_or(0);
        if used + character_width > width - 1 {
            break;
        }
        result.push(character);
        used += character_width;
    }
    result.push('…');
    result
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for logical_line in text.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for character in logical_line.chars() {
            let character_width = UnicodeWidthChar::width(character).unwrap_or(0);
            if used > 0 && used + character_width > width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(character);
            used += character_width;
        }
        rows.push(row);
    }
    rows
}

fn chars_width(chars: &[char]) -> usize {
    chars
        .iter()
        .map(|character| UnicodeWidthChar::width(*character).unwrap_or(0))
        .sum()
}

fn index_for_width(chars: &[char], desired: usize) -> usize {
    let mut width = 0;
    for (index, character) in chars.iter().enumerate() {
        let character_width = UnicodeWidthChar::width(*character).unwrap_or(0);
        if width + character_width > desired {
            return index;
        }
        width += character_width;
    }
    chars.len()
}

fn normalize_paste(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
        .chars()
        .filter(|character| !character.is_control() || *character == '\n')
        .collect()
}

struct MultilineInputView {
    rows: Vec<String>,
    cursor_row: usize,
    cursor_column: usize,
    total_rows: usize,
}

fn multiline_input_view(
    chars: &[char],
    cursor: usize,
    width: usize,
    max_rows: usize,
) -> MultilineInputView {
    const PREFIX: &str = "你> ";
    const CONTINUATION: &str = "    ";

    let cursor = cursor.min(chars.len());
    let prefix_width = UnicodeWidthStr::width(PREFIX);
    let content_width = width.saturating_sub(prefix_width);
    let mut bounds = Vec::new();
    let mut start = 0;
    for (index, character) in chars.iter().enumerate() {
        if *character == '\n' {
            bounds.push((start, index));
            start = index + 1;
        }
    }
    bounds.push((start, chars.len()));

    let current_line = bounds
        .iter()
        .position(|(start, end)| cursor >= *start && cursor <= *end)
        .unwrap_or(bounds.len() - 1);
    let max_rows = max_rows.max(1);
    let window_start = current_line.saturating_sub(max_rows - 1);
    let mut rows = Vec::new();
    let mut cursor_row = 0;
    let mut cursor_column = prefix_width;

    for (line_index, (start, end)) in bounds.iter().enumerate().skip(window_start).take(max_rows) {
        let local_cursor = if line_index == current_line {
            cursor - *start
        } else {
            end - start
        };
        let (visible, offset) = input_view(&chars[*start..*end], local_cursor, content_width);
        rows.push(format!(
            "{}{visible}",
            if line_index == 0 {
                PREFIX
            } else {
                CONTINUATION
            }
        ));
        if line_index == current_line {
            cursor_row = line_index - window_start;
            cursor_column = prefix_width + offset;
        }
    }

    MultilineInputView {
        rows,
        cursor_row,
        cursor_column,
        total_rows: bounds.len(),
    }
}

/// 返回输入窗口及光标的显示列，确保中文不会被按字符数误算。
fn input_view(chars: &[char], cursor: usize, width: usize) -> (String, usize) {
    if width == 0 {
        return (String::new(), 0);
    }
    let cursor = cursor.min(chars.len());
    let cursor_budget = width.saturating_sub(1).max(1);
    let mut start = cursor;
    let mut offset = 0;
    while start > 0 {
        let character_width = UnicodeWidthChar::width(chars[start - 1]).unwrap_or(0);
        if offset + character_width > cursor_budget {
            break;
        }
        offset += character_width;
        start -= 1;
    }

    let mut visible = String::new();
    let mut used = 0;
    for &character in &chars[start..] {
        let character_width = UnicodeWidthChar::width(character).unwrap_or(0);
        if used + character_width > width {
            break;
        }
        visible.push(character);
        used += character_width;
    }
    (visible, offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_tui_does_not_initialize_a_terminal_backend() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let tui = Tui::new(input, TuiHandle::new(false))?;

        assert!(tui.ratatui_terminal.is_none());
        Ok(())
    }

    #[test]
    fn edit_operations_preserve_unicode_boundaries() {
        let mut edit = EditState::default();
        edit.set_text("修复 add（溢出）");
        edit.backspace();
        assert_eq!(edit.text(), "修复 add（溢出");
        edit.insert('）');
        assert_eq!(edit.text(), "修复 add（溢出）");
        edit.backspace();
        edit.delete();
        assert_eq!(edit.text(), "修复 add（溢出");
    }

    #[test]
    fn multiline_edit_moves_vertically_by_display_width() {
        let mut edit = EditState::default();
        edit.set_text("第一行\n短\n第三行");
        edit.cursor = 8;

        assert!(edit.move_up());
        assert_eq!(edit.cursor, 5);
        assert!(edit.move_up());
        assert_eq!(edit.cursor, 2);
        assert!(!edit.move_up());
        assert!(edit.move_down());
        assert_eq!(edit.cursor, 5);
        assert!(edit.move_down());
        assert_eq!(edit.cursor, 8);

        edit.move_home();
        assert_eq!(edit.cursor, 6);
        edit.move_end();
        assert_eq!(edit.cursor, 9);
    }

    #[test]
    fn paste_is_normalized_without_submitting_lines() {
        let mut edit = EditState::default();
        edit.insert_str("/粘贴\r\n第二行\tX\u{7}");
        assert_eq!(edit.text(), "/粘贴\n第二行    X");

        let view = multiline_input_view(&edit.chars, edit.cursor, 40, 2);
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.total_rows, 2);
        assert_eq!(view.cursor_row, 1);
        assert!(view.rows[1].ends_with("第二行    X"));
    }

    #[test]
    fn multiline_input_window_keeps_the_cursor_visible() {
        let mut edit = EditState::default();
        edit.set_text("第一\n第二\n第三");
        let view = multiline_input_view(&edit.chars, edit.cursor, 30, 2);
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.total_rows, 3);
        assert_eq!(view.cursor_row, 1);
        assert!(view.rows[0].ends_with("第二"));
        assert!(view.rows[1].ends_with("第三"));
    }

    #[test]
    fn history_navigation_restores_the_current_draft() {
        let mut edit = EditState {
            history: vec!["第一个任务".to_owned(), "第二个任务".to_owned()],
            ..EditState::default()
        };
        edit.set_text("尚未发送的草稿");
        edit.previous();
        assert_eq!(edit.text(), "第二个任务");
        edit.previous();
        assert_eq!(edit.text(), "第一个任务");
        edit.next();
        assert_eq!(edit.text(), "第二个任务");
        edit.next();
        assert_eq!(edit.text(), "尚未发送的草稿");
    }

    #[test]
    fn fit_and_wrap_respect_terminal_display_width() {
        assert!(UnicodeWidthStr::width(fit("genome-vr 项目", 8).as_str()) <= 8);
        let rows = wrap_text("中文abc", 4);
        assert_eq!(rows, vec!["中文", "abc"]);
        assert!(
            rows.iter()
                .all(|row| UnicodeWidthStr::width(row.as_str()) <= 4)
        );
    }

    #[test]
    fn input_view_keeps_unicode_cursor_in_the_visible_window() {
        let chars: Vec<char> = "中文输入测试".chars().collect();
        let (visible, cursor) = input_view(&chars, chars.len(), 6);
        assert!(UnicodeWidthStr::width(visible.as_str()) <= 6);
        assert!(cursor <= 5);
        assert!(visible.ends_with('试'));
    }

    #[test]
    fn scrolling_is_clamped_and_page_down_returns_to_the_bottom() {
        let mut scroll = ScrollState::default();
        assert_eq!(scroll.visible_start(100, 80, 20), (80, 80));

        for _ in 0..20 {
            scroll.page_up(100, 20);
        }
        assert_eq!(scroll.visible_start(100, 80, 20), (0, 80));

        scroll.page_down(20);
        assert_eq!(scroll.visible_start(100, 80, 20), (19, 80));
        for _ in 0..20 {
            scroll.page_down(20);
        }
        assert_eq!(scroll.visible_start(100, 80, 20), (80, 80));
    }

    #[test]
    fn wheel_scrolling_moves_by_lines_and_respects_bounds() {
        let mut scroll = ScrollState::default();
        scroll.visible_start(100, 80, 20);

        scroll.scroll_up(3, 100, 20);
        assert_eq!(scroll.visible_start(100, 80, 20).0, 77);
        scroll.scroll_up(200, 100, 20);
        assert_eq!(scroll.visible_start(100, 80, 20).0, 0);

        scroll.scroll_down(3);
        assert_eq!(scroll.visible_start(100, 80, 20).0, 3);
        scroll.scroll_down(200);
        assert_eq!(scroll.visible_start(100, 80, 20).0, 80);
    }

    #[test]
    fn appended_rows_do_not_move_a_scrolled_viewport() {
        let mut scroll = ScrollState::default();
        scroll.visible_start(100, 80, 20);
        scroll.page_up(100, 20);
        assert_eq!(scroll.visible_start(100, 80, 20).0, 61);

        let (start, max_offset) = scroll.visible_start(110, 80, 20);
        assert_eq!(start, 61);
        assert_eq!(max_offset, 90);
        assert_eq!(scroll.offset, 29);
    }

    #[test]
    fn resizing_does_not_count_rewrapped_rows_as_new_output() {
        let mut scroll = ScrollState::default();
        scroll.visible_start(100, 80, 20);
        scroll.page_up(100, 20);
        scroll.visible_start(100, 80, 20);

        let (start, _) = scroll.visible_start(140, 40, 20);
        assert_eq!(start, 101);
        assert_eq!(scroll.offset, 19);
    }

    #[test]
    fn status_events_keep_turn_timing_until_finish_turn() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.begin_turn();

        tui.handle_event(StreamEvent::Stage(ExecutionStage::Model))?;
        assert_eq!(tui.handle.status(), "模型推理中");
        tui.handle_event(StreamEvent::ToolStarted {
            name: "read_file".to_owned(),
            used: 2,
        })?;
        assert_eq!(tui.tool_calls_used, 2);
        assert_eq!(tui.handle.status(), "工具 read_file");
        tui.handle_event(StreamEvent::ToolFinished {
            name: "read_file".to_owned(),
            used: 2,
            elapsed_ms: 1_500,
            outcome: ToolOutcome::Failed,
        })?;
        assert_eq!(tui.handle.status(), "read_file 失败 · 1.5s");

        tui.handle_event(StreamEvent::Finished)?;
        assert!(tui.turn_started.is_some());
        assert_eq!(tui.handle.status(), "read_file 失败 · 1.5s");

        tui.finish_turn()?;
        assert!(tui.turn_started.is_none());
        assert_eq!(tui.handle.status(), "空闲");
        Ok(())
    }

    #[test]
    fn status_report_lists_model_and_tool_details() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.begin_turn();
        tui.handle_event(StreamEvent::ModelStarted)?;
        tui.handle_event(StreamEvent::ModelFinished {
            elapsed_ms: 12,
            usage: Some(TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 3,
                total_tokens: 13,
                cached_input_tokens: None,
            }),
        })?;
        tui.handle_event(StreamEvent::ModelStarted)?;
        tui.handle_event(StreamEvent::ToolFinished {
            name: "read_file".to_owned(),
            used: 1,
            elapsed_ms: 25,
            outcome: ToolOutcome::Succeeded,
        })?;

        let report = tui.status_report();
        assert!(report.contains("模型请求：2 次 · token 10+3=13"));
        assert!(report.contains("#1 12ms · prompt 10 · completion 3 · total 13"));
        assert!(report.contains("#2 请求中／尚未返回"));
        assert!(report.contains("工具调用：1/32"));
        assert!(report.contains("#1 read_file · 成功 · 25ms"));
        Ok(())
    }

    #[test]
    fn restored_execution_report_rebuilds_status() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.restore_execution_report(ExecutionReport {
            elapsed_ms: 1_250,
            model_requests: vec![ModelRequestRecord {
                index: 1,
                elapsed_ms: 12,
                usage: Some(TokenUsage {
                    prompt_tokens: 10,
                    completion_tokens: 3,
                    total_tokens: 13,
                    cached_input_tokens: None,
                }),
                ..Default::default()
            }],
            tool_calls: vec![ToolCallRecord {
                name: "read_file".to_owned(),
                used: 1,
                elapsed_ms: 25,
                outcome: ToolOutcome::Succeeded,
            }],
            lane_id: None,
            execution_id: None,
            ..Default::default()
        });

        assert_eq!(tui.model_metrics.requests, 1);
        assert_eq!(tui.model_metrics.total_tokens, 13);
        assert_eq!(tui.tool_calls_used, 1);
        let report = tui.status_report();
        assert!(report.contains("本轮 1.2s"));
        assert!(report.contains("模型请求：1 次 · token 10+3=13"));
        assert!(report.contains("#1 read_file · 成功 · 25ms"));
        let exported = tui.execution_report();
        assert_eq!(exported.elapsed_ms, 1_250);
        assert_eq!(exported.model_requests.len(), 1);
        assert_eq!(exported.tool_calls.len(), 1);
        Ok(())
    }

    #[test]
    fn foreground_report_preserves_measurement_attempts_and_failure() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.set_model("test-model");
        tui.handle_event(StreamEvent::Stage(ExecutionStage::Working))?;
        tui.handle_event(StreamEvent::ModelMeasured {
            measurement: crate::model::RequestMeasurement {
                model: "test-model".to_owned(),
                message_chars: 100,
                history_chars: 80,
                tool_schema_chars: 20,
                prefix_hash: "hash".to_owned(),
                profile: "default".to_owned(),
            },
        })?;
        tui.handle_event(StreamEvent::ModelAttempt { attempt: 1 })?;
        tui.handle_event(StreamEvent::ModelAttempt { attempt: 2 })?;
        tui.handle_event(StreamEvent::ModelFailed {
            error_kind: "timeout".to_owned(),
        })?;
        tui.handle_event(StreamEvent::ModelFinished {
            elapsed_ms: 42,
            usage: Some(TokenUsage {
                prompt_tokens: 100,
                completion_tokens: 20,
                total_tokens: 120,
                cached_input_tokens: Some(64),
            }),
        })?;
        let report = tui.execution_report();
        assert_eq!(report.model, "test-model");
        let request = &report.model_requests[0];
        assert_eq!(request.stage, Some(ExecutionStage::Working));
        assert_eq!(request.attempts, 2);
        assert_eq!(request.error_kind.as_deref(), Some("timeout"));
        assert_eq!(
            request
                .usage
                .as_ref()
                .and_then(|usage| usage.cached_input_tokens),
            Some(64)
        );
        assert_eq!(
            request.measurement.as_ref().map(|item| item.history_chars),
            Some(80)
        );
        Ok(())
    }

    #[test]
    fn model_metrics_accumulate_only_foreground_usage() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.begin_turn();

        tui.handle_event(StreamEvent::ModelStarted)?;
        tui.handle_event(StreamEvent::ModelFinished {
            elapsed_ms: 12,
            usage: Some(TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 3,
                total_tokens: 13,
                cached_input_tokens: None,
            }),
        })?;
        tui.handle_event(StreamEvent::ModelStarted)?;
        tui.handle_event(StreamEvent::ModelFinished {
            elapsed_ms: 42,
            usage: Some(TokenUsage {
                prompt_tokens: 5,
                completion_tokens: 2,
                total_tokens: 7,
                cached_input_tokens: None,
            }),
        })?;

        assert_eq!(tui.model_metrics.requests, 2);
        assert_eq!(tui.model_metrics.last_elapsed_ms, Some(42));
        assert_eq!(tui.model_metrics.prompt_tokens, 15);
        assert_eq!(tui.model_metrics.completion_tokens, 5);
        assert_eq!(tui.model_metrics.total_tokens, 20);

        tui.handle_background_progress(StreamEvent::ModelFinished {
            elapsed_ms: 99,
            usage: Some(TokenUsage {
                prompt_tokens: 100,
                completion_tokens: 100,
                total_tokens: 200,
                cached_input_tokens: None,
            }),
        })?;
        assert_eq!(tui.model_metrics.total_tokens, 20);
        assert_eq!(tui.model_metrics.last_elapsed_ms, Some(42));

        tui.begin_turn();
        assert_eq!(tui.model_metrics.requests, 0);
        assert_eq!(tui.model_metrics.total_tokens, 0);
        Ok(())
    }

    #[test]
    fn background_progress_does_not_change_foreground_tool_count() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.handle_event(StreamEvent::ToolStarted {
            name: "read_file".to_owned(),
            used: 2,
        })?;

        tui.handle_background_progress(StreamEvent::ToolStarted {
            name: "write_file".to_owned(),
            used: 9,
        })?;
        assert_eq!(tui.tool_calls_used, 2);
        assert_eq!(tui.handle.status(), "后台工具 write_file");

        tui.handle_background_progress(StreamEvent::ToolFinished {
            name: "write_file".to_owned(),
            used: 9,
            elapsed_ms: 25,
            outcome: ToolOutcome::Succeeded,
        })?;
        assert_eq!(tui.tool_calls_used, 2);
        assert_eq!(tui.handle.status(), "后台 write_file 成功 · 25ms");

        tui.handle_background_progress(StreamEvent::Text("Worker 原文".to_owned()))?;
        assert!(!tui.agent_open);
        Ok(())
    }

    #[test]
    fn multiline_input_only_reduces_the_content_area() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        assert_eq!(tui.current_body_height(24), 19);

        tui.edit.set_text("第一行\n第二行\n第三行");
        assert_eq!(tui.current_body_height(24), 17);
        assert_eq!(tui.current_body_height(8), 2);
        Ok(())
    }

    #[test]
    fn running_events_scroll_without_losing_ordinary_input() -> anyhow::Result<()> {
        use crossterm::event::{KeyEvent, MouseEvent};

        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        for index in 0..100 {
            tui.push_output(&format!("第 {index} 行"), LineKind::System);
        }
        let total_rows = tui.rendered_rows(80).len();
        tui.scroll.visible_start(total_rows, 80, 20);

        let (control, redraw) = tui.process_running_event(Event::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        )))?;
        assert_eq!(control, TuiControl::None);
        assert!(redraw);
        assert_eq!(tui.edit.text(), "x");

        let (control, redraw) = tui.process_running_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }))?;
        assert_eq!(control, TuiControl::None);
        assert!(redraw);
        assert!(tui.scroll.offset > 0);
        assert_eq!(tui.edit.text(), "x");

        let (control, redraw) = tui.process_running_event(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))?;
        assert_eq!(control, TuiControl::None);
        assert!(redraw);
        assert_eq!(tui.pending_submissions, VecDeque::from(["x".to_owned()]));
        assert!(tui.edit.text().is_empty());
        assert!(
            tui.queue_hint()
                .expect("应显示队列提示")
                .contains("下一条：x")
        );

        tui.edit.set_text("/queue drop 1");
        let (control, _) = tui.process_running_event(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))?;
        assert_eq!(control, TuiControl::None);
        assert!(tui.pending_submissions.is_empty());

        let (control, _) = tui.process_running_event(Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )))?;
        assert_eq!(control, TuiControl::Cancel);
        Ok(())
    }

    #[test]
    fn command_panel_navigates_and_submits_commands() -> anyhow::Result<()> {
        use crossterm::event::KeyEvent;

        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.process_edit_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE));
        assert_eq!(
            tui.panel.as_ref().map(|panel| panel.kind),
            Some(PanelKind::Commands)
        );

        tui.process_edit_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let action = tui.process_edit_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(action, EditAction::Submit(command) if command == "/status history"));
        assert!(tui.panel.is_none());

        tui.process_edit_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE));
        tui.process_edit_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(tui.panel.is_none());
        let action = tui.process_edit_key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
        assert!(matches!(action, EditAction::Submit(command) if command == "/status"));
        Ok(())
    }

    #[test]
    fn queue_panel_deletes_and_clears_pending_input() -> anyhow::Result<()> {
        use crossterm::event::KeyEvent;

        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.pending_submissions = VecDeque::from(["第一条".to_owned(), "第二条".to_owned()]);
        tui.process_edit_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
        tui.process_edit_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));

        tui.process_edit_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(
            tui.pending_submissions,
            VecDeque::from(["第一条".to_owned()])
        );
        tui.process_edit_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(tui.pending_submissions.is_empty());
        assert!(tui.panel.is_some());
        tui.process_edit_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(tui.panel.is_none());
        Ok(())
    }

    #[test]
    fn queue_commands_report_drop_and_clear_pending_input() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.pending_submissions =
            VecDeque::from(["第一条\n带详情".to_owned(), "第二条".to_owned()]);

        let report = tui.queue_report();
        assert!(report.contains("待提交输入：2 条"));
        assert!(report.contains("#1 第一条 带详情"));
        assert!(report.contains("#2 第二条"));

        assert!(tui.queue_command("/queue drop 1")?);
        assert_eq!(
            tui.pending_submissions,
            VecDeque::from(["第二条".to_owned()])
        );
        assert!(tui.queue_command("/queue drop 9")?);
        assert_eq!(tui.pending_submissions.len(), 1);
        assert!(tui.queue_command("/queue clear")?);
        assert!(tui.pending_submissions.is_empty());
        assert_eq!(tui.queue_report(), "输入队列为空。");
        Ok(())
    }

    #[test]
    fn render_snapshot_tracks_real_state_changes() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        let baseline = tui.render_snapshot(80, 24);
        assert_eq!(baseline, tui.render_snapshot(80, 24));

        tui.edit.insert('x');
        assert!(tui.render_snapshot(80, 24).edit_revision > baseline.edit_revision);
        tui.handle.set_status("执行中");
        assert!(tui.render_snapshot(80, 24).shared_revision > baseline.shared_revision);

        let activity = Arc::new(AtomicUsize::new(0));
        tui.set_background_activity(Arc::clone(&activity));
        activity.fetch_add(1, Ordering::SeqCst);
        assert_eq!(tui.render_snapshot(80, 24).background_count, 1);

        tui.handle_event(StreamEvent::ToolStarted {
            name: "read_file".to_owned(),
            used: 3,
        })?;
        assert_eq!(tui.render_snapshot(80, 24).tool_calls_used, 3);
        tui.handle_event(StreamEvent::ModelFinished {
            elapsed_ms: 42,
            usage: Some(TokenUsage {
                prompt_tokens: 5,
                completion_tokens: 2,
                total_tokens: 7,
                cached_input_tokens: None,
            }),
        })?;
        let snapshot = tui.render_snapshot(80, 24);
        assert_eq!(snapshot.model_elapsed_ms, Some(42));
        assert_eq!(snapshot.model_total_tokens, 7);

        tui.pending_submissions.push_back("下一条".to_owned());
        assert_ne!(
            snapshot.queue_signature,
            tui.render_snapshot(80, 24).queue_signature
        );
        Ok(())
    }

    #[test]
    fn no_op_edits_do_not_advance_revision() {
        let mut edit = EditState::default();
        let revision = edit.revision;
        edit.backspace();
        edit.move_up();
        edit.move_down();
        edit.previous();
        edit.next();
        assert_eq!(edit.revision, revision);
    }

    #[test]
    fn approval_updates_shared_status_without_a_tty() {
        let handle = TuiHandle::new(false);
        let observed = handle.with_approval_terminal("等待审批", || {
            assert_eq!(handle.status(), "等待审批");
            assert!(handle.is_suspended());
            true
        });
        assert!(observed);
        assert_eq!(handle.status(), "执行中");
        assert!(!handle.is_suspended());
    }

    #[test]
    fn tui_approval_waits_without_suspending_fullscreen() {
        let handle = TuiHandle::new(true);
        let worker_handle = handle.clone();
        let worker = std::thread::spawn(move || {
            worker_handle.request_approval(
                "等待命令执行审批",
                "命令执行审批",
                "git status\n工作目录：/project",
                || panic!("TTY 审批不应进入行式输入回退"),
            )
        });

        for _ in 0..100 {
            if handle.approval_pending() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let prompt = handle.approval_snapshot().expect("应显示审批弹窗");
        assert_eq!(prompt.title, "命令执行审批");
        assert!(prompt.detail.contains("git status"));
        assert!(!handle.is_suspended());
        assert_eq!(handle.status(), "等待命令执行审批");

        assert!(handle.resolve_approval(true));
        assert!(worker.join().expect("审批线程不应崩溃"));
        assert!(!handle.approval_pending());
        assert_eq!(handle.status(), "执行中");
    }

    #[test]
    fn approval_keys_do_not_leak_into_text_input() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        let prompt = || ApprovalPrompt {
            title: "文件写入审批".to_owned(),
            detail: "修改 src/main.rs".to_owned(),
            decision: None,
        };
        tui.handle.state.lock().expect("状态锁不可用").approval = Some(prompt());

        assert!(matches!(
            tui.process_edit_key(crossterm::event::KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE
            )),
            EditAction::None
        ));
        assert!(tui.edit.text().is_empty());
        assert!(matches!(
            tui.process_edit_key(crossterm::event::KeyEvent::new(
                KeyCode::Char('y'),
                KeyModifiers::NONE
            )),
            EditAction::None
        ));
        assert_eq!(
            tui.handle
                .approval_snapshot()
                .and_then(|prompt| prompt.decision),
            Some(true)
        );

        tui.handle.state.lock().expect("状态锁不可用").approval = Some(prompt());
        assert!(matches!(
            tui.process_edit_key(crossterm::event::KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE
            )),
            EditAction::None
        ));
        assert_eq!(
            tui.handle
                .approval_snapshot()
                .and_then(|prompt| prompt.decision),
            Some(false)
        );
        Ok(())
    }

    #[test]
    fn proposal_shortcuts_return_decisions_and_allow_discussion() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.pending_proposal = Some("目标：测试提案".to_owned());

        assert!(matches!(
            tui.process_edit_key(crossterm::event::KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE
            )),
            EditAction::None
        ));
        assert!(tui.pending_proposal.is_some());
        assert!(tui.edit.text().is_empty());

        assert!(matches!(
            tui.process_edit_key(crossterm::event::KeyEvent::new(
                KeyCode::Char('y'),
                KeyModifiers::NONE
            )),
            EditAction::ProposalDecision(true)
        ));
        assert!(tui.pending_proposal.is_none());

        tui.pending_proposal = Some("目标：测试提案".to_owned());
        assert!(matches!(
            tui.process_edit_key(crossterm::event::KeyEvent::new(
                KeyCode::Char('n'),
                KeyModifiers::NONE
            )),
            EditAction::ProposalDecision(false)
        ));
        assert!(tui.pending_proposal.is_none());

        tui.pending_proposal = Some("目标：测试提案".to_owned());
        assert!(matches!(
            tui.process_edit_key(crossterm::event::KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE
            )),
            EditAction::None
        ));
        assert!(tui.pending_proposal.is_none());
        Ok(())
    }

    #[test]
    fn mouse_capture_defaults_off_for_native_selection() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        assert!(!tui.mouse_capture);
        assert!(tui.queue_command("/mouse")?);
        assert!(tui.mouse_capture);
        assert!(tui.queue_command("/mouse")?);
        assert!(!tui.mouse_capture);
        Ok(())
    }

    #[test]
    fn log_menu_submits_the_selected_terminal_level() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.set_terminal_log_level(LogLevel::Info);
        assert!(tui.queue_command("/log")?);
        assert_eq!(
            tui.panel.as_ref().map(|panel| panel.kind),
            Some(PanelKind::Logs)
        );
        assert_eq!(tui.panel.as_ref().map(|panel| panel.selected), Some(3));

        let action = tui.process_panel_key(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ));
        assert!(matches!(action, EditAction::Submit(command) if command == "/log terminal info"));
        assert!(GENOME_LOGO.contains("____"));
        assert!(GENOME_LOGO.is_ascii());
        Ok(())
    }

    #[test]
    fn ratatui_welcome_layout_works_at_multiple_sizes() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let input = Input::open(&directory.path().join("history.txt"))?;
        let mut tui = Tui::new(input, TuiHandle::new(false))?;
        tui.welcome_visible = true;
        let full_hero = ansi_lines(GENOME_HERO);
        assert_eq!(full_hero.len(), 19);
        assert_eq!(ansi_lines(GENOME_HERO_COMPACT).len(), 9);
        assert!(full_hero.iter().flat_map(|line| &line.spans).any(|span| {
            matches!(span.style.fg, Some(Color::Rgb(..)))
                && span.style.add_modifier.contains(Modifier::REVERSED)
        }));
        for (width, height) in [(120, 40), (80, 24), (40, 18)] {
            let backend = ratatui::backend::TestBackend::new(width, height);
            let mut terminal = ratatui::Terminal::new(backend)?;
            terminal.draw(|frame| tui.render_frame(frame, 0, 0))?;
            let buffer = terminal.backend().buffer();
            let content = buffer
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(content.contains("GENOME CLI"));
            assert!(content.contains("Genomic Sequence"));
            assert!(content.contains('🬂'));
            assert!(buffer.content().iter().any(|cell| {
                cell.symbol() == "🬂" && (cell.fg != Color::Reset || cell.bg != Color::Reset)
            }));
            assert!(content.contains("╭"));
            assert!(content.contains("╯"));
        }
        assert_eq!(centered_rect(Rect::new(0, 0, 80, 18), 24, 3).x, 28);

        tui.welcome_visible = true;
        let _ = tui.process_edit_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        ));
        assert!(!tui.welcome_visible);
        Ok(())
    }

    #[test]
    fn shared_logs_are_bounded_and_split_into_lines() {
        let handle = TuiHandle::new(false);
        handle.push_log("第一行\n第二行\n");
        let state = handle.state.lock().expect("状态锁不可用");
        assert_eq!(
            state.logs.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["第一行", "第二行"]
        );
    }
}
