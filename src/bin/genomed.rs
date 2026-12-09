//! Genome 后台服务入口：复用同一可执行文件中的完整宿主装配。

fn main() {
    if let Err(error) = run() {
        eprintln!("无法启动 genomed：{error:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let current = std::env::current_exe()?;
    let genome = current.with_file_name("genome-vr");
    let mut command = std::process::Command::new(&genome);
    command.args(["service", "run"]);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        Err(error.into())
    }

    #[cfg(not(unix))]
    {
        let status = command.status()?;
        if !status.success() {
            anyhow::bail!("genome-vr service run 返回 {status}");
        }
        Ok(())
    }
}
