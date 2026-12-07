use std::{
    io::Read,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

pub(super) const MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct CancellationState {
    cancelled: AtomicBool,
    children: Mutex<Vec<Weak<CancellationState>>>,
    notify: tokio::sync::Notify,
}

/// 跨 Agent future 与 blocking 工具线程共享的层级协作式取消标记。
#[derive(Clone, Default)]
pub(crate) struct CancellationToken {
    state: Arc<CancellationState>,
}

impl CancellationToken {
    pub(crate) fn child(&self) -> Self {
        let child = Self::default();
        let mut children = self
            .state
            .children
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.is_cancelled() {
            drop(children);
            child.cancel();
        } else {
            children.push(Arc::downgrade(&child.state));
        }
        child
    }

    pub(crate) fn cancel(&self) {
        self.state.cancelled.store(true, Ordering::Release);
        self.state.notify.notify_waiters();
        // 为尚未完成首次轮询的异步等待者保留一个通知许可。
        self.state.notify.notify_one();
        let children = self
            .state
            .children
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
            .collect::<Vec<_>>();
        for child in children.into_iter().filter_map(|child| child.upgrade()) {
            CancellationToken { state: child }.cancel();
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::Acquire)
    }

    pub(crate) async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        self.state.notify.notified().await;
    }
}

#[derive(Debug)]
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

/// 运行子进程，支持输出限制、超时和协作式取消。
pub(super) fn run_bounded(
    mut command: Command,
    timeout: Duration,
    cancellation: &CancellationToken,
) -> anyhow::Result<ProcessOutput> {
    if cancellation.is_cancelled() {
        bail!("外部工具已被取消，不再启动进程");
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    #[cfg(unix)]
    command.process_group(0);

    let mut child = command.spawn().context("无法启动外部工具进程")?;
    let stdout = child.stdout.take().context("无法获取工具 stdout")?;
    let stderr = child.stderr.take().context("无法获取工具 stderr")?;

    let stdout_reader = thread::spawn(move || read_bounded(stdout));
    let stderr_reader = thread::spawn(move || read_bounded(stderr));
    let started = Instant::now();

    let status = loop {
        if cancellation.is_cancelled() {
            terminate_process_tree(&mut child);
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            bail!("外部工具已被用户或整轮任务取消");
        }

        if let Some(status) = child.try_wait().context("无法检查工具进程状态")? {
            break status;
        }

        if started.elapsed() >= timeout {
            terminate_process_tree(&mut child);
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();

            bail!("外部工具执行超过 {:?}，进程组已终止", timeout);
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

#[cfg(unix)]
fn terminate_process_tree(child: &mut Child) {
    // process_group(0) 让子进程使用自身 PID 作为 PGID。
    // 负 PID 将信号发给整个进程组，而不只是直接子进程。
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.wait();
}

#[cfg(not(unix))]
fn terminate_process_tree(child: &mut Child) {
    // 当前非 Unix 后端只终止直接子进程；完整树取消需要 Job Object。
    let _ = child.kill();
    let _ = child.wait();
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

        let output = run_bounded(
            command,
            Duration::from_secs(10),
            &CancellationToken::default(),
        )?;

        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("cargo"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn timeout_stops_the_process_group() {
        let mut command = Command::new("sh");
        command.arg("-c").arg("sleep 30 & wait");

        let started = Instant::now();
        let error = run_bounded(
            command,
            Duration::from_millis(20),
            &CancellationToken::default(),
        )
        .unwrap_err();

        assert!(error.to_string().contains("进程组已终止"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_stops_the_process_group() {
        let mut command = Command::new("sh");
        command.arg("-c").arg("sleep 30 & wait");
        let cancellation = CancellationToken::default();
        let canceller = cancellation.clone();

        thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            canceller.cancel();
        });

        let started = Instant::now();
        let error = run_bounded(command, Duration::from_secs(30), &cancellation).unwrap_err();

        assert!(error.to_string().contains("取消"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn cancelled_child_never_starts_a_process() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let output = directory.path().join("should-not-exist");
        let parent = CancellationToken::default();
        let child = parent.child();
        parent.cancel();
        assert!(child.is_cancelled());

        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!("touch '{}'", output.display()));
        let error = run_bounded(command, Duration::from_secs(30), &child).unwrap_err();
        assert!(error.to_string().contains("不再启动进程"));
        assert!(!output.exists());
        Ok(())
    }
}
