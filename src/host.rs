//! 前台与 daemon 共用的宿主装配；不负责用户交互流程。

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use chrono::Utc;
use genome_vr::{
    agent::AgentLimits,
    background::BackgroundEvent,
    config::{GatewayConfig, WorkspaceConfig},
    lifecycle::{
        AppPaths,
        daemon::{ApprovalHub, ServiceCommandApprover, ServiceMcpApprover, ServiceWriteApprover},
    },
    model::{HttpProvider, model_http_client},
    model_routing::ModelRole,
    orchestrator::Orchestrator,
    session::Session,
    skill::SkillRegistry,
    tool::{
        BuiltinToolProvider, CommandApprover, McpApprover, McpToolProvider, ToolRegistry,
        WriteApprover,
    },
    tui::TuiHandle,
};
use tracing::{info, warn};

use super::{
    DEFAULT_SESSION, SYSTEM_PROMPT,
    approvals::{CliCommandApprover, CliMcpApprover, CliWriteApprover},
    session_path, work_store_for,
};

pub(super) struct Host {
    pub session: Session,
    pub orchestrator: Orchestrator<HttpProvider>,
    pub background_events: tokio::sync::mpsc::UnboundedReceiver<BackgroundEvent>,
    pub approval_hub: Option<ApprovalHub>,
    pub gateway_config: GatewayConfig,
    pub workspace_config: WorkspaceConfig,
    pub default_workspace: PathBuf,
    pub model_name: String,
    pub tool_count: usize,
    pub limits: AgentLimits,
    pub skills: Arc<SkillRegistry>,
}

pub(super) async fn bootstrap(
    paths: &AppPaths,
    ui: TuiHandle,
    daemon_mode: bool,
) -> anyhow::Result<Host> {
    let config = paths.load_config()?;

    // Config 包含 api_key，因此不打印完整配置。
    info!("配置文件加载完成");

    let client = model_http_client(
        &config.base_url,
        Duration::from_millis(config.request_timeout_ms),
        &config.proxy,
    )?;

    let model_name = config.model.clone();
    let mut tools_config = config.tools.clone();
    let mcp_config = config.mcp.clone();
    let mut skills_config = config.skills.clone();
    let orchestration_config = config.orchestration.clone();
    let gateway_config = config.gateway.clone();
    let workspace_config = config.workspace.clone();
    let lane_profiles = config.lanes.clone();
    if !paths.is_development() {
        for path in &mut skills_config.paths {
            if path.is_relative() {
                *path = paths.root().join(&*path);
            }
        }
    }
    if skills_config.enabled && !tools_config.builtin.iter().any(|name| name == "load_skill") {
        tools_config.builtin.push("load_skill".to_owned());
    }
    let provider = HttpProvider::new(client, config.clone());

    // 本地工具与 MCP 工具共用动态发现和原子注册管线。
    let project_root = std::env::current_dir().context("无法获取项目根目录")?;
    let default_workspace = if paths.is_development() {
        project_root.clone()
    } else {
        paths.root().join("workspace")
    };
    std::fs::create_dir_all(&default_workspace)
        .with_context(|| format!("无法创建工作区：{}", default_workspace.display()))?;
    let skills = Arc::new(SkillRegistry::new(&project_root, &skills_config.paths));
    if skills_config.enabled {
        let count = skills.reload()?;
        info!(count, "Skill 目录加载完成");
    }
    let approval_hub = daemon_mode.then(ApprovalHub::default);
    let write_approver: Arc<dyn WriteApprover> = if let Some(hub) = &approval_hub {
        Arc::new(ServiceWriteApprover { hub: hub.clone() })
    } else {
        Arc::new(CliWriteApprover { ui: ui.clone() })
    };
    let command_approver: Arc<dyn CommandApprover> = if let Some(hub) = &approval_hub {
        Arc::new(ServiceCommandApprover { hub: hub.clone() })
    } else {
        Arc::new(CliCommandApprover { ui: ui.clone() })
    };
    let mcp_approver: Arc<dyn McpApprover> = if let Some(hub) = &approval_hub {
        Arc::new(ServiceMcpApprover { hub: hub.clone() })
    } else {
        Arc::new(CliMcpApprover { ui: ui.clone() })
    };
    let default_path = session_path(DEFAULT_SESSION, paths)?;
    let session = Session::load_or_create(&default_path, SYSTEM_PROMPT)?;
    let work_db = work_store_for(&session)?.path().to_path_buf();
    let tools = ToolRegistry::new();
    let mut builtin = BuiltinToolProvider::new(
        project_root.clone(),
        write_approver,
        command_approver,
        tools_config,
    )
    .with_work_db(work_db);
    if skills_config.enabled {
        builtin = builtin.with_skills(Arc::clone(&skills));
    }
    let loaded_count = tools.load_from(&mut builtin).await?;
    info!(loaded_count, "内置工具动态加载完成");
    let tools = Arc::new(tools);

    for server in mcp_config
        .servers
        .into_iter()
        .filter(|server| server.enabled)
    {
        let server_name = server.name.clone();
        match McpToolProvider::connect_with_approver(server, mcp_approver.clone()).await {
            Ok(mut provider) => match tools.load_from(&mut provider).await {
                Ok(_) => {
                    let _reload_task = provider.spawn_reload_listener(Arc::clone(&tools));
                }
                Err(error) => {
                    warn!(server = server_name, error = %format!("{error:#}"), "MCP 工具注册失败");
                }
            },
            Err(error) => {
                warn!(server = server_name, error = %format!("{error:#}"), "MCP Server 连接失败，已跳过");
            }
        }
    }

    let mut work_store = work_store_for(&session)?;
    let recovery = work_store.recover_interrupted_work(Utc::now())?;
    info!(?recovery, "启动中断恢复检查完成");
    let tool_count = tools.len();
    let limits = provider.agent_limits();
    let default_workspace_root =
        workspace_config.root_for_session(DEFAULT_SESSION, &default_workspace);
    let mut orchestrator = Orchestrator::with_limits(provider, work_store, tools, limits)
        .with_project_root(default_workspace_root)
        .with_workspace_scan_timeout(Duration::from_millis(workspace_config.scan_timeout_ms))
        .with_vertical_slicing(orchestration_config.vertical_slicing)
        .with_lane_profiles(lane_profiles);
    if skills_config.enabled {
        orchestrator = orchestrator.with_skill_registry(Arc::clone(&skills));
    }
    let mut profile_providers = std::collections::BTreeMap::new();
    for role in ModelRole::ALL {
        let Some(profile) = config.profile_for_role(role) else {
            continue;
        };
        if !profile_providers.contains_key(profile) {
            let resolved = config.for_profile(profile)?;
            let client = model_http_client(
                &resolved.base_url,
                Duration::from_millis(resolved.request_timeout_ms),
                &resolved.proxy,
            )?;
            profile_providers.insert(profile.to_owned(), HttpProvider::new(client, resolved));
        }
        orchestrator = orchestrator.with_role_provider(role, profile_providers[profile].clone());
        info!(role = role.as_str(), profile, "模型角色路由已启用");
    }
    let background_events = orchestrator.enable_background();

    info!(
        session_path = %session.path().display(),
        restored_messages = session.messages().len(),
        tool_count,
        "Orchestrator 初始化完成"
    );

    Ok(Host {
        session,
        orchestrator,
        background_events,
        approval_hub,
        gateway_config,
        workspace_config,
        default_workspace,
        model_name,
        tool_count,
        limits,
        skills,
    })
}
