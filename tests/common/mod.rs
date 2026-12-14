//! 真实模型评测的共享归档接缝；不进入发布二进制。

use std::{fs, path::PathBuf};

/// 保留临时夹具的生命周期，并在成功或失败退出时归档真实 WorkStore。
pub struct EvaluationFixture {
    _directory: tempfile::TempDir,
    pub root: PathBuf,
    scenario: String,
}

impl EvaluationFixture {
    pub fn from_current_test() -> anyhow::Result<Self> {
        let scenario = std::thread::current()
            .name()
            .unwrap_or("unknown")
            .replace("::", "-");
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        Ok(Self {
            _directory: directory,
            root,
            scenario,
        })
    }
}

impl Drop for EvaluationFixture {
    fn drop(&mut self) {
        let Some(base) = std::env::var_os("GENOME_EVAL_DIR") else {
            return;
        };
        let destination = PathBuf::from(base).join(&self.scenario);
        let archive = || -> anyhow::Result<()> {
            fs::create_dir_all(&destination)?;
            let local_database = self.root.join("work.db");
            let daemon_database = self.root.join("home/.agent/default/work.db");
            let database = if daemon_database.is_file() {
                daemon_database
            } else {
                local_database
            };
            let database_archived = database.is_file();
            if database_archived {
                // 测试退出前把 WAL 合并进主库，归档不能遗漏最后一条执行或请求账本。
                rusqlite::Connection::open(&database)?
                    .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
                fs::copy(&database, destination.join("work.db"))?;
            }
            fs::write(
                destination.join("archive.json"),
                serde_json::to_vec_pretty(&serde_json::json!({
                    "scenario": self.scenario,
                    "database_archived": database_archived,
                    "thread_panicking": std::thread::panicking(),
                }))?,
            )?;
            Ok(())
        };
        if let Err(error) = archive() {
            eprintln!("评测数据库归档失败：{}：{error:#}", self.scenario);
        }
    }
}
