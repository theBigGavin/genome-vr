//! Runbook 运行与步骤恢复事实的持久化。

use super::*;

fn runbook_status_str(status: &RunbookStatus) -> &'static str {
    match status {
        RunbookStatus::Running => "running",
        RunbookStatus::Succeeded => "succeeded",
        RunbookStatus::Failed => "failed",
        RunbookStatus::Cancelled => "cancelled",
    }
}

fn runbook_status_from_str(value: &str) -> anyhow::Result<RunbookStatus> {
    match value {
        "running" => Ok(RunbookStatus::Running),
        "succeeded" => Ok(RunbookStatus::Succeeded),
        "failed" => Ok(RunbookStatus::Failed),
        "cancelled" => Ok(RunbookStatus::Cancelled),
        _ => bail!("未知 Runbook 状态：{value}"),
    }
}

impl WorkStore {
    pub fn begin_runbook(
        &mut self,
        run_id: &str,
        manifest_hash: &str,
    ) -> anyhow::Result<std::collections::BTreeSet<String>> {
        let transaction = self.transaction_with_immediate()?;
        let existing = transaction
            .query_row(
                "SELECT manifest_hash FROM runbook_runs WHERE run_id = ?1",
                [run_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if existing
            .as_deref()
            .is_some_and(|hash| hash != manifest_hash)
        {
            bail!("Runbook ID 已对应不同执行清单；如需修改步骤请使用新 ID");
        }
        transaction.execute(
            "INSERT OR IGNORE INTO runbook_runs (run_id, manifest_hash, status, updated_at)
             VALUES (?1, ?2, 'running', ?3)",
            params![run_id, manifest_hash, Utc::now().to_rfc3339()],
        )?;
        transaction.execute(
            "UPDATE runbook_runs SET status = 'running', updated_at = ?2 WHERE run_id = ?1",
            params![run_id, Utc::now().to_rfc3339()],
        )?;
        let completed = transaction
            .prepare(
                "SELECT step_id FROM runbook_steps WHERE run_id = ?1 AND status = 'succeeded'",
            )?
            .query_map([run_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
        transaction.commit()?;
        Ok(completed)
    }

    pub fn record_runbook_step(
        &self,
        run_id: &str,
        result: &RunbookStepResult,
    ) -> anyhow::Result<()> {
        self.connection.execute(
            "INSERT INTO runbook_steps
             (run_id, step_id, status, attempt, exit_code, elapsed_ms, stdout_log, stderr_log, error, updated_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(run_id, step_id) DO UPDATE SET
                 status = excluded.status,
                 attempt = runbook_steps.attempt + 1,
                 exit_code = excluded.exit_code,
                 elapsed_ms = excluded.elapsed_ms,
                 stdout_log = excluded.stdout_log,
                 stderr_log = excluded.stderr_log,
                 error = excluded.error,
                 updated_at = excluded.updated_at",
            params![
                run_id,
                result.id,
                runbook_status_str(&result.status),
                result.exit_code,
                result.elapsed_ms,
                result.stdout_log,
                result.stderr_log,
                result.error,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn runbook_steps(&self, run_id: &str) -> anyhow::Result<Vec<RunbookStepResult>> {
        let mut statement = self.connection.prepare(
            "SELECT step_id, status, attempt, exit_code, elapsed_ms, stdout_log, stderr_log, error
             FROM runbook_steps WHERE run_id = ?1 ORDER BY rowid",
        )?;
        let records = statement
            .query_map([run_id], |row| {
                Ok(RunbookStepResult {
                    id: row.get(0)?,
                    status: runbook_status_from_str(&row.get::<_, String>(1)?).map_err(
                        |error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                1,
                                rusqlite::types::Type::Text,
                                Box::new(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    error.to_string(),
                                )),
                            )
                        },
                    )?,
                    attempt: row.get(2)?,
                    exit_code: row.get(3)?,
                    elapsed_ms: row.get(4)?,
                    stdout_log: row.get(5)?,
                    stderr_log: row.get(6)?,
                    error: row.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(records)
    }

    pub fn finish_runbook(&self, run_id: &str, status: RunbookStatus) -> anyhow::Result<()> {
        self.connection.execute(
            "UPDATE runbook_runs SET status = ?2, updated_at = ?3 WHERE run_id = ?1",
            params![run_id, runbook_status_str(&status), Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }
}
