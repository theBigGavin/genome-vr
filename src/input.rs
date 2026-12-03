use std::path::{Path, PathBuf};

use anyhow::Context;
use rustyline::{
    DefaultEditor, Editor,
    config::{Config, EditMode},
    error::ReadlineError,
};

/// 带持久化历史的终端输入。
///
/// rustyline 负责方向键、光标、删除和 Unicode 宽度计算，
/// 本项目不再自己解析转义序列或删除 UTF-8 字节。
pub struct Input {
    editor: DefaultEditor,
    history_path: PathBuf,
}

impl Input {
    pub fn open(history_path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = history_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("无法创建输入历史目录：{}", parent.display()))?;
        }

        let config = Config::builder()
            .edit_mode(EditMode::Emacs)
            .history_ignore_space(true)
            .history_ignore_dups(true)?
            .build();
        let mut editor = Editor::with_config(config)?;

        if history_path.exists() {
            editor
                .load_history(history_path)
                .with_context(|| format!("无法加载输入历史：{}", history_path.display()))?;
        }

        Ok(Self {
            editor,
            history_path: history_path.to_path_buf(),
        })
    }

    /// 返回 None 表示 Ctrl-C、Ctrl-D 或输入流结束。
    pub fn read_line(&mut self, prompt: &str) -> anyhow::Result<Option<String>> {
        match self.editor.readline(prompt) {
            Ok(line) => {
                if !line.trim().is_empty() {
                    self.record(&line)?;
                }
                Ok(Some(line))
            }
            Err(ReadlineError::Interrupted | ReadlineError::Eof) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// 记录并立即落盘，进程异常退出时也尽量保留最近输入。
    pub fn record(&mut self, line: &str) -> anyhow::Result<()> {
        let _ = self.editor.add_history_entry(line)?;
        self.editor
            .save_history(&self.history_path)
            .with_context(|| format!("无法保存输入历史：{}", self.history_path.display()))?;
        Ok(())
    }

    pub fn entries(&self) -> Vec<String> {
        self.editor
            .history()
            .iter()
            .map(ToOwned::to_owned)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_round_trip_preserves_multiline_input() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("history.txt");
        let mut input = Input::open(&path)?;
        input.record("第一行\n第二行")?;

        let restored = Input::open(&path)?;
        assert_eq!(restored.entries(), vec!["第一行\n第二行".to_owned()]);
        Ok(())
    }

    #[test]
    fn history_round_trip_preserves_chinese_input() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("history.txt");
        let mut input = Input::open(&path)?;

        input.record("修复 add（溢出）")?;
        input.record("第二个任务")?;

        let restored = Input::open(&path)?;
        assert_eq!(
            restored.entries(),
            vec!["修复 add（溢出）".to_owned(), "第二个任务".to_owned()]
        );
        Ok(())
    }
}
