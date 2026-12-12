use std::io::{self, IsTerminal, Write};

use crate::model::StreamEvent;
use tracing_subscriber::fmt::writer::BoxMakeWriter;

/// 终端日志使用暗色，与正常回答区分；重定向时不添加 ANSI。
pub struct DimStderr;

impl Write for DimStderr {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut stderr = io::stderr();
        let styled = stderr.is_terminal();

        if styled {
            stderr.write_all(b"\x1b[2m")?;
        }
        let written = stderr.write(buffer)?;
        if styled {
            stderr.write_all(b"\x1b[0m")?;
        }

        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stderr().flush()
    }
}

pub fn log_writer() -> BoxMakeWriter {
    BoxMakeWriter::new(|| DimStderr)
}

/// 统一负责用户提示、Agent 消息与消息边界。
///
/// 后续动画、token 统计、耗时、菜单等能力应在这里扩展，而不是散落在模型层。
pub struct Terminal<W: Write> {
    writer: W,
    styled: bool,
    agent_open: bool,
    streamed_text: bool,
}

impl Terminal<io::Stdout> {
    pub fn stdout() -> Self {
        let styled = io::stdout().is_terminal();
        Self::new(io::stdout(), styled)
    }
}

impl<W: Write> Terminal<W> {
    pub fn new(writer: W, styled: bool) -> Self {
        Self {
            writer,
            styled,
            agent_open: false,
            streamed_text: false,
        }
    }

    pub fn user_prompt_text(&self) -> String {
        if self.styled {
            "\x1b[1;36m你>\x1b[0m ".to_owned()
        } else {
            "你> ".to_owned()
        }
    }

    pub fn user_prompt(&mut self) -> io::Result<()> {
        let prompt = self.user_prompt_text();
        self.write(prompt.as_bytes())
    }

    pub fn agent_delta(&mut self, text: &str) -> io::Result<()> {
        self.start_agent_message()?;
        self.write(text.as_bytes())
    }

    pub fn agent_message(&mut self, text: &str) -> io::Result<()> {
        self.agent_delta(text)?;
        self.finish_agent_message()
    }

    /// 幂等结束：重复调用不会输出多余换行。
    pub fn finish_agent_message(&mut self) -> io::Result<()> {
        if self.agent_open {
            self.write(b"\n")?;
            self.agent_open = false;
        }
        Ok(())
    }

    pub fn handle_event(&mut self, event: StreamEvent) -> io::Result<()> {
        match event {
            StreamEvent::Text(text) => self.agent_delta(&text),
            StreamEvent::Finished => self.finish_agent_message(),
            StreamEvent::Stage(_)
            | StreamEvent::ModelStarted
            | StreamEvent::ModelFinished { .. }
            | StreamEvent::ToolStarted { .. }
            | StreamEvent::ToolFinished { .. }
            | StreamEvent::ModelAttempt { .. }
            | StreamEvent::ModelMeasured { .. }
            | StreamEvent::ModelFailed { .. }
            | StreamEvent::WorkItem { .. } => Ok(()),
        }
    }

    /// 开始一轮新的主对话，重置上一轮是否收到流式文本的状态。
    pub fn begin_turn(&mut self) {
        self.streamed_text = false;
    }

    pub fn has_streamed_text(&self) -> bool {
        self.streamed_text
    }

    pub fn into_inner(self) -> W {
        self.writer
    }

    fn start_agent_message(&mut self) -> io::Result<()> {
        if !self.agent_open {
            if self.styled {
                self.write("\x1b[1;32m助手>\x1b[0m ".as_bytes())?;
            } else {
                self.write("助手> ".as_bytes())?;
            }
            self.agent_open = true;
            self.streamed_text = true;
        }
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_is_idempotent_and_does_not_duplicate_newlines() {
        let mut terminal = Terminal::new(Vec::new(), false);
        terminal.agent_delta("hello").unwrap();
        terminal.finish_agent_message().unwrap();
        terminal.finish_agent_message().unwrap();

        assert_eq!(
            String::from_utf8(terminal.into_inner()).unwrap(),
            "助手> hello\n"
        );
    }

    #[test]
    fn two_messages_have_independent_prefixes_and_boundaries() {
        let mut terminal = Terminal::new(Vec::new(), false);
        terminal.agent_message("first").unwrap();
        terminal.agent_message("second").unwrap();

        assert_eq!(
            String::from_utf8(terminal.into_inner()).unwrap(),
            "助手> first\n助手> second\n"
        );
    }

    #[test]
    fn finished_event_closes_before_following_text() {
        let mut terminal = Terminal::new(Vec::new(), false);
        terminal
            .handle_event(StreamEvent::Text("回答".to_owned()))
            .unwrap();
        terminal.handle_event(StreamEvent::Finished).unwrap();

        assert!(!terminal.agent_open);
        assert_eq!(
            String::from_utf8(terminal.into_inner()).unwrap(),
            "助手> 回答\n"
        );
    }

    #[test]
    fn begin_turn_resets_streaming_state_for_non_streaming_messages() {
        let mut terminal = Terminal::new(Vec::new(), false);
        terminal.agent_delta("first").unwrap();
        terminal.finish_agent_message().unwrap();
        assert!(terminal.has_streamed_text());

        terminal.begin_turn();
        assert!(!terminal.has_streamed_text());
    }

    #[test]
    fn finish_without_an_open_message_does_not_write() {
        let mut terminal = Terminal::new(Vec::new(), false);
        terminal.finish_agent_message().unwrap();
        assert!(terminal.into_inner().is_empty());
    }
}
