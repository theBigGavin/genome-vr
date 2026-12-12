//! 只读效率报告，聚合安装目录中的真实工作库。

use std::{fs, path::PathBuf};

use anyhow::{Context, bail};

use super::AppPaths;
use crate::{
    efficiency::{EfficiencyFilter, EfficiencySummary},
    work::WorkStore,
};

pub fn efficiency(paths: &AppPaths, arguments: &[String]) -> anyhow::Result<String> {
    let mut filter = EfficiencyFilter::default();
    let mut index = 0;
    while index < arguments.len() {
        let (target, value) = match arguments[index].as_str() {
            "--session" => (&mut filter.session_id, arguments.get(index + 1)),
            "--plan" => (&mut filter.plan_id, arguments.get(index + 1)),
            "--lane" => (&mut filter.lane_id, arguments.get(index + 1)),
            "--work-item" => (&mut filter.work_item_id, arguments.get(index + 1)),
            flag => bail!("未知 report efficiency 参数：{flag}"),
        };
        let value = value.context("报告筛选参数缺少值")?.clone();
        *target = Some(value);
        index += 2;
    }

    let mut summary = EfficiencySummary::default();
    for database in databases(paths, filter.session_id.as_deref())? {
        let store = WorkStore::open(&database)?;
        summary.merge(&store.efficiency_summary(&filter)?);
    }
    let scope = if let Some(session) = &filter.session_id {
        format!("Session {session}")
    } else if filter.lane_id.is_some() || filter.plan_id.is_some() || filter.work_item_id.is_some()
    {
        "全部 Session（应用筛选）".to_owned()
    } else {
        "全部 Session".to_owned()
    };
    Ok(summary.render(&scope))
}

fn databases(paths: &AppPaths, session: Option<&str>) -> anyhow::Result<Vec<PathBuf>> {
    if let Some(session) = session {
        if session.is_empty()
            || !session.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
            })
        {
            bail!("会话 ID 只能包含 ASCII 字母、数字、- 和 _");
        }
        let path = paths.agent_dir().join(session).join("work.db");
        return Ok(if path.is_file() {
            vec![path]
        } else {
            Vec::new()
        });
    }
    let root = paths.agent_dir();
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut databases = fs::read_dir(&root)
        .with_context(|| format!("无法读取工作库目录：{}", root.display()))?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|entry| entry.path().join("work.db"))
        .filter(|path| path.is_file())
        .take(1_000)
        .collect::<Vec<_>>();
    databases.sort();
    Ok(databases)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ExecutionReport, ModelRequestRecord, TokenUsage};

    #[test]
    fn report_aggregates_real_work_databases() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let paths = AppPaths::with_root(directory.path().to_path_buf());
        let store = WorkStore::open(&paths.agent_dir().join("default").join("work.db"))?;
        store.save_execution_report(&ExecutionReport {
            model_requests: vec![ModelRequestRecord {
                index: 1,
                usage: Some(TokenUsage {
                    prompt_tokens: 10,
                    completion_tokens: 2,
                    total_tokens: 12,
                    cached_input_tokens: Some(8),
                }),
                ..Default::default()
            }],
            ..Default::default()
        })?;
        let output = efficiency(&paths, &["--session".to_owned(), "default".to_owned()])?;
        assert!(output.contains("模型请求：1 次"));
        assert!(output.contains("命中 8"));
        assert!(output.contains("未命中 2"));
        assert!(output.contains("Session default"));
        Ok(())
    }

    #[test]
    fn report_rejects_unsafe_session_id() {
        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(directory.path().to_path_buf());
        assert!(efficiency(&paths, &["--session".to_owned(), "../x".to_owned()]).is_err());
    }
}
