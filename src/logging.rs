use std::sync::{Arc, Mutex};

use tracing_subscriber::EnvFilter;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Off,
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub const ALL: [Self; 6] = [
        Self::Off,
        Self::Error,
        Self::Warn,
        Self::Info,
        Self::Debug,
        Self::Trace,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "error" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            "trace" => Some(Self::Trace),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogSettings {
    pub terminal: LogLevel,
    pub file: LogLevel,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            terminal: LogLevel::Debug,
            file: LogLevel::Debug,
        }
    }
}

type ReloadCallback = dyn Fn(LogLevel) -> anyhow::Result<()> + Send + Sync;

/// 运行时修改两路日志过滤器；回调由 subscriber 初始化处注入，避免暴露复杂泛型。
#[derive(Clone)]
pub struct LogControl {
    settings: Arc<Mutex<LogSettings>>,
    terminal_reload: Arc<ReloadCallback>,
    file_reload: Arc<ReloadCallback>,
}

impl LogControl {
    pub fn new<T, F>(terminal_reload: T, file_reload: F) -> Self
    where
        T: Fn(LogLevel) -> anyhow::Result<()> + Send + Sync + 'static,
        F: Fn(LogLevel) -> anyhow::Result<()> + Send + Sync + 'static,
    {
        Self {
            settings: Arc::new(Mutex::new(LogSettings::default())),
            terminal_reload: Arc::new(terminal_reload),
            file_reload: Arc::new(file_reload),
        }
    }

    pub fn settings(&self) -> LogSettings {
        self.settings
            .lock()
            .map(|settings| *settings)
            .unwrap_or_default()
    }

    pub fn set_terminal(&self, level: LogLevel) -> anyhow::Result<()> {
        (self.terminal_reload)(level)?;
        if let Ok(mut settings) = self.settings.lock() {
            settings.terminal = level;
        }
        Ok(())
    }

    pub fn set_file(&self, level: LogLevel) -> anyhow::Result<()> {
        (self.file_reload)(level)?;
        if let Ok(mut settings) = self.settings.lock() {
            settings.file = level;
        }
        Ok(())
    }
}

/// 终端保留本项目的调试信息，依赖库只显示 WARN，避免按键协议干扰输入。
pub fn terminal_filter() -> EnvFilter {
    terminal_filter_for(LogLevel::Debug)
}

pub fn terminal_filter_for(level: LogLevel) -> EnvFilter {
    if level == LogLevel::Off {
        return EnvFilter::new("off");
    }
    EnvFilter::new(format!(
        "genome_vr={},rustyline=warn,reqwest=warn,hyper=warn",
        level.as_str()
    ))
}

/// 文件保留更多网络与执行细节，但不记录 rustyline DEBUG。
pub fn file_filter() -> EnvFilter {
    file_filter_for(LogLevel::Debug)
}

pub fn file_filter_for(level: LogLevel) -> EnvFilter {
    if level == LogLevel::Off {
        return EnvFilter::new("off");
    }
    EnvFilter::new(format!(
        "genome_vr={},rustyline=info,reqwest=info,hyper=info",
        level.as_str()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_keep_project_logs_and_suppress_key_debug() {
        let terminal = terminal_filter().to_string();
        let file = file_filter().to_string();

        assert!(terminal.contains("genome_vr=debug"));
        assert!(terminal.contains("rustyline=warn"));
        assert!(file.contains("rustyline=info"));
        assert!(file.contains("reqwest=info"));
        assert_eq!(terminal_filter_for(LogLevel::Off).to_string(), "off");
    }

    #[test]
    fn runtime_control_updates_each_destination_independently() -> anyhow::Result<()> {
        let control = LogControl::new(|_| Ok(()), |_| Ok(()));
        control.set_terminal(LogLevel::Off)?;
        control.set_file(LogLevel::Trace)?;
        assert_eq!(control.settings().terminal, LogLevel::Off);
        assert_eq!(control.settings().file, LogLevel::Trace);
        assert_eq!(LogLevel::parse("WARNING"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("invalid"), None);
        Ok(())
    }
}
