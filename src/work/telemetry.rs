//! 执行报告的持久化、保留策略与读取。

use super::*;

#[derive(Clone, Debug)]
pub struct StoredExecutionReport {
    pub id: i64,
    pub created_at: DateTime<Utc>,
    pub report: ExecutionReport,
}

impl WorkStore {
    pub fn save_execution_report(&self, report: &ExecutionReport) -> anyhow::Result<()> {
        let report_json = serde_json::to_string(report)?;
        let created_at = Utc::now();
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute(
            "INSERT INTO execution_reports (report_json, created_at) VALUES (?1, ?2)",
            params![report_json, created_at.to_rfc3339()],
        )?;
        let report_id = transaction.last_insert_rowid();
        efficiency::record_request_ledger(self, &transaction, report, report_id, created_at)?;
        transaction.execute(
            "DELETE FROM execution_reports
             WHERE id NOT IN (
                 SELECT id FROM execution_reports ORDER BY id DESC LIMIT 50
             )",
            [],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn latest_execution_report(&self) -> anyhow::Result<Option<ExecutionReport>> {
        let report_json = self
            .connection
            .query_row(
                "SELECT report_json FROM execution_reports ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        report_json
            .map(|json| serde_json::from_str(&json).context("执行报告 JSON 已损坏"))
            .transpose()
    }

    pub fn execution_report_count(&self) -> anyhow::Result<u64> {
        Ok(self
            .connection
            .query_row("SELECT COUNT(*) FROM execution_reports", [], |row| {
                row.get(0)
            })?)
    }

    pub fn execution_reports(
        &self,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<Vec<StoredExecutionReport>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);
        let mut statement = self.connection.prepare(
            "SELECT id, report_json, created_at FROM execution_reports
             ORDER BY id DESC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = statement
            .query_map(params![limit, offset], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        rows.into_iter()
            .map(|(id, report_json, created_at)| {
                let report = serde_json::from_str(&report_json)
                    .with_context(|| format!("执行报告 #{id} JSON 已损坏"))?;
                let created_at = DateTime::parse_from_rfc3339(&created_at)
                    .with_context(|| format!("执行报告 #{id} 时间格式已损坏"))?
                    .with_timezone(&Utc);
                Ok(StoredExecutionReport {
                    id,
                    created_at,
                    report,
                })
            })
            .collect()
    }

    /// 按逻辑 profile 汇总真实 Token，模型名相同的不同路由仍可区分。
    pub fn profile_usage(&self) -> anyhow::Result<Vec<(String, u64)>> {
        let records = self
            .connection
            .prepare(
                "SELECT profile, COALESCE(SUM(total_tokens), 0)
                 FROM model_request_ledger GROUP BY profile ORDER BY profile",
            )?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_ledger_gains_default_profile_without_rewriting_history() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("work.db");
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE model_request_ledger (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                report_id INTEGER NOT NULL,
                execution_id TEXT NOT NULL,
                request_index INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                session_id TEXT,
                plan_id TEXT,
                lane_id TEXT,
                work_item_id TEXT,
                role TEXT NOT NULL,
                stage TEXT NOT NULL,
                model TEXT NOT NULL,
                succeeded INTEGER NOT NULL,
                attempts INTEGER NOT NULL,
                elapsed_ms INTEGER NOT NULL,
                prompt_tokens INTEGER,
                completion_tokens INTEGER,
                total_tokens INTEGER,
                cached_input_tokens INTEGER,
                message_chars INTEGER NOT NULL,
                history_chars INTEGER NOT NULL,
                tool_schema_chars INTEGER NOT NULL,
                prefix_hash TEXT NOT NULL,
                error_kind TEXT,
                UNIQUE(report_id, request_index)
            )",
        )?;
        let store = WorkStore::open(&path)?;
        store.connection.execute(
            "INSERT INTO model_request_ledger (
                report_id, execution_id, request_index, created_at, role, stage, model,
                succeeded, attempts, elapsed_ms, total_tokens,
                message_chars, history_chars, tool_schema_chars, prefix_hash
            ) VALUES (1, 'legacy', 1, '2026-01-01T00:00:00Z', 'main', 'routing',
                      'legacy-model', 1, 1, 10, 120, 100, 80, 20, 'hash')",
            [],
        )?;
        assert_eq!(store.profile_usage()?, vec![("default".to_owned(), 120)]);
        Ok(())
    }
}
