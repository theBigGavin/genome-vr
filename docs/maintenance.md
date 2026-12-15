# 文档维护规则

## 1. 强制原则

**每个提交都必须包含与其行为变化相匹配的文档更新。** 文档不是发布后补写的宣传材料，而是实现的一部分。没有文档更新的提交，应明确检查是否遗漏；纯机械格式化也应至少复核维护清单，避免长期形成例外。

## 2. 变更映射

| 变更 | 必须复核并更新 |
|---|---|
| 配置入口、合并规则、Lane 类型、角色、Skill、MCP | `README.md`、`docs/configuration.md`、`docs/architecture.md` |
| 主 Agent 职责、Lane 边界、模块移动、并发模型 | `README.md`、`docs/architecture.md`、`docs/development.md` |
| 提案、切片、工作单、重试、恢复、Evidence | `docs/execution-and-evidence.md`、`docs/decisions.md` |
| 新增工具、测试方法、开发流程 | `README.md`、`docs/development.md` |
| Release、安装、服务、doctor、更新与回滚 | `README.md`、`docs/installation.md`、`docs/architecture.md`、`docs/development.md` |
| 架构原则、否决方案、重要取舍 | `docs/decisions.md` 及受影响专题文档 |
| 仅重构且行为不变 | 相关模块文档的代码地图、测试说明和维护记录；快照必须证明行为不变 |
| 工程约束或 `AGENTS.md` | `AGENTS.md`、`docs/maintenance.md` 及受影响专题文档 |

## 3. 提交前检查清单

- [ ] 文档中的文件名、模块名、命令和配置字段与代码一致；
- [ ] README 的快速开始可以在干净检出后执行；
- [ ] 未把计划中的能力写成已经实现；
- [ ] 已写明重要的安全边界、失败行为和当前限制；
- [ ] 配置示例不含真实密钥或本地绝对路径；
- [ ] Markdown 相对链接有效；
- [ ] 角色提示词变化已同步快照；
- [ ] 测试数量以本次实际输出为准，不在文档中写需要持续手工维护的总数；
- [ ] 完整测试、Clippy、`cargo test --test documentation`、`python3 scripts/check_release.py` 和 `git diff --check` 已运行；
- [ ] 修复或功能完成后已按持续交付授权发布并升级 mini1，记录真实 Release、服务健康和任务验收结果；
- [ ] `.github/workflows/ci.yml` 覆盖同一套默认质量门禁，且不包含真实模型 API 调用；
- [ ] 提交说明同时覆盖行为、验证和文档变化。
- [ ] 新机制已核对相关论文、官方实践或开源实现，并在 ADR 记录采用与拒绝理由。
- [ ] 新增规划、反思、并行和扫描路径具有明确资源上限及失败行为，性能结论有实测依据。

## 4. 文档所有权

- `docs/genome-design.md`：产品、概念、目标架构、数据权属、阶段路线和防止拼凑的统一基线；
- `README.md`：项目入口、当前能力和快速开始，保持简洁；
- `AGENTS.md`：一页式工程守则，约束所有修改本项目的智能体；只保留高优先级规则并链接专题文档，不复制完整设计；
- `docs/architecture.md`：系统边界、数据权属、模块职责和并发；
- `docs/configuration.md`：唯一配置规范及全部配置语义；
- `docs/installation.md`：Release、安装目录、doctor、服务、更新与回滚；
- `docs/execution-and-evidence.md`：执行状态机、恢复和证据不变量；
- `docs/development.md`：开发者操作方法和测试路径；
- `docs/decisions.md`：为什么这样设计，以及明确不采用什么；
- `docs/maintenance.md`：本规则，不允许只在口头约定。

当专题文档与代码冲突时，代码是行为事实来源，但必须在同一提交中修正文档，而不是长期保留“文档以后再改”。

## 5. 提交说明建议

```text
<类型>: <实际行为变化>

<可选正文：关键设计取舍、兼容性、验证范围和文档更新>
```

提交前应检查 `git diff --stat` 是否同时包含实现、测试和对应文档。真实模型测试需要单独报告，不能用默认忽略测试冒充已经验证。
