use tracing_subscriber::EnvFilter;

/// 终端保留本项目的 DEBUG 信息，依赖库只显示 WARN 或 INFO。
/// 特别是 rustyline 的按键缓冲区调试不能干扰用户输入。
pub fn terminal_filter() -> EnvFilter {
    EnvFilter::new("genome_vr=debug,rustyline=warn,reqwest=warn,hyper=warn")
}

/// 文件保留更多网络与执行细节，便于事后排错，但不记录 rustyline DEBUG。
pub fn file_filter() -> EnvFilter {
    EnvFilter::new("genome_vr=debug,rustyline=info,reqwest=info,hyper=info")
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
    }
}
