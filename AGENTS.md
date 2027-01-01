# Fictil（软陶）仓库协作约定

## Git 提交规范

本仓库所有提交（含子代理创建的提交）必须遵循 **Conventional Commits + 中文主题** 格式：

```text
<type>(<scope>): <中文简明描述>
```

- 常用 `<type>`：`feat`、`fix`、`docs`、`chore`、`refactor`、`test`、`perf`、`style`、`ci`。
- 示例：
  - `feat(studio): 新增 M1 应用库、四模式导入、密钥/BYOK 弹窗、审批卡与 AI 模型设置界面`
  - `fix(m0): 修复 M0 整分支代码评审遗留问题`
  - `docs(m1): 新增 M1 源码导入、密钥/BYOK 代理与 AI 智能体实施计划`
  - `chore(ui): 配置 pnpm 12 对 esbuild 的 allowBuilds 白名单`
- 禁止使用英文提交主题（技术专有名词、类型名、命令名或标识符如 `UTF-8 BOM`、`DPAPI`、`BYOK`、`Cargo.lock` 可保留英文）。
- 派发任何会执行 `git commit` 的子代理时，必须在派发提示词中显式要求使用中文提交主题，不得直接照搬英文计划书中的示例提交信息。

## 工程环境约束

- 目标平台：Windows 10 1903+ / Windows 11 x64（完整兼容家庭版，零管理员权限、无内核驱动、无 DLL 注入）。
- 本地 Git 仓库使用 **SHA-256** 对象格式。
- UI 国际化的 `apps/web-ui/src/i18n/locales/zh-CN.json` 与 `en.json` 必须保持严格键对齐。
- 读取用户或外部仓库的 JSON 文件（如 `fictil.manifest.json`、`package.json`、`settings.json`、`bootstrap.json`）时，必须先剥离可选前导 UTF-8 BOM（`\u{feff}`），兼容 Windows PowerShell 5.1 等工具写入的文件。
