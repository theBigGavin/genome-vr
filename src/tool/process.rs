use std::{
    io::Read,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};

pub(super) const MAX_OUTPUT_BYTES: usize = 64 * 1024;

pub(super) struct ProcessOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) output_truncated: bool,
}

struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

/// 运行子进程，持续排空输出管道，并限制内存中的输出大小。
///
/// 超时会 kill 并 wait 直接子进程；目前不建立进程组，因此后代进程
/// 需要由更上层的沙箱或进程组策略管理。
pub(super) fn run_bounded(
    mut command: Command,
    timeout: Duration,
) -> anyhow::Result<ProcessOutput> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = command.spawn().context("无法启动外部工具进程")?;
    let stdout = child.stdout.take().context("无法获取工具 stdout")?;
    let stderr = child.stderr.take().context("无法获取工具 stderr")?;

    // 两个管道必须同时读取，否则大量 stderr 可能反过来阻塞子进程。
    let stdout_reader = thread::spawn(move || read_bounded(stdout));
    let stderr_reader = thread::spawn(move || read_bounded(stderr));
    let started = Instant::now();

    let status = loop {
        if let Some(status) = child.try_wait().context("无法检查工具进程状态")? {
            break status;
        }

        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();

            // 等待读取线程退出，避免遗留持有管道的后台线程。
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();

            bail!("外部工具执行超过 {:?}，进程已终止", timeout);
        }

        thread::sleep(Duration::from_millis(10));
    };

    let stdout = stdout_reader
        .join()
        .map_err(|_| anyhow::anyhow!("stdout 读取线程异常"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| anyhow::anyhow!("stderr 读取线程异常"))??;

    Ok(ProcessOutput {
        status,
        stdout: stdout.bytes,
        stderr: stderr.bytes,
        output_truncated: stdout.truncated || stderr.truncated,
    })
}

/// 只保留前 limit 字节，但继续读取并丢弃剩余内容，防止子进程阻塞。
fn read_bounded(mut reader: impl Read) -> std::io::Result<Capture> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8192];
    let mut truncated = false;

    loop {
        let count = reader.read(&mut buffer)?;

        if count == 0 {
            break;
        }

        let remaining = MAX_OUTPUT_BYTES.saturating_sub(bytes.len());
        let keep = remaining.min(count);
        bytes.extend_from_slice(&buffer[..keep]);

        if keep < count {
            truncated = true;
        }
    }

    Ok(Capture { bytes, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_process_captures_stdout() -> anyhow::Result<()> {
        let mut command = Command::new("cargo");
        command.arg("--version");

        let output = run_bounded(command, Duration::from_secs(10))?;

        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("cargo"));
        Ok(())
    }
}
