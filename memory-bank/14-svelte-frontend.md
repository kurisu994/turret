---
name: 14-svelte-frontend
description: Svelte 应用壳、三栏交互、版本化状态与虚拟列表
paths:
  - "src/*.ts"
  - "src/*.svelte"
  - "src/app.css"
  - "src/app/**"
  - "src/components/**"
  - "src/stores/**"
  - "src/lib/actions.ts"
  - "src/lib/actions/**"
  - "index.html"
  - "svelte.config.js"
  - "vite.config.ts"
  - "tsconfig.json"
  - "package.json"
  - "pnpm-workspace.yaml"
---

# Svelte 前端

## 入口与分工

- `src/main.ts` 挂载 `#app` 并裁决右键。`App.svelte` 协调窗口、仓库和任务。组件消费 `$stores` 的 Runes 状态，经 `$lib/ipc` 和 `$lib/ipc_m11` 调用后端。禁止直接访问 Tauri API、执行 Git 或保管凭据。
- pnpm、Svelte 5、TypeScript strict、Vite 和 Tailwind CSS。`App.svelte` 组装三栏，`src/app/` 存放窗口、分支、同步等控制器和子视图。设计变量归 `src/app.css`。`vite.config.ts` 负责 ES Worker、别名和 Vitest 的 Runes 编译，改后验证构建与测试。
- `layout.svelte.ts` 负责窗口和分栏恢复，检查 900px 窄窗、缩放、屏幕移除和 Working Copy 上下分栏。拖动使用 Pointer Events，避免 HTML5 原生拖放。控件区防误选，输入、Diff 和提交详情保留复制能力。

## 切换与并发

1. `repo.svelte.ts` 的 `applySnapshot` 先验 `repoId` 和选择代次。同仓要求 `stateVersion` 严增、`indexVersion` 不回退。只有匹配的一次性 `reloadToken` 允许两版本均相等的回放。切换仓库后旧窗口响应不得写回。
2. Diff 比对请求 ID、路径、基准、忽略空白、双版本和分片。历史详情绑定提交与父节点，刷新或切父要废弃旧请求。拒绝迟到的引用树。
3. `draft.svelte.ts` 分仓管理用户原稿、Amend 前的原稿和 AI 流式预览。切换 Amend 先停生成，回填期间保护手工输入，取消恢复原稿。50/72 是软提示。Hook 拒绝、取消、切仓、Unborn 快照到达时都要验证不会丢稿。
4. 失败、取消、卸载和切仓时回收任务与订阅。`toolbar/Activity.svelte` 区分取消请求与终态。`toolbar/Sync.svelte`、`Branch.svelte`、`Push.svelte` 的请求去重与异步表单关闭须绑定仓库和会话代次，不得仅按 `actionId` 跨仓污染；Fetch 解析远端名不得截断含 `/` 的名称；写后重扫失败恢复须解除后端 `needs_recovery`，不能仅发普通刷新。

## 交互约定

- `lib/actions.ts` 与 `lib/actions/` 定义动作目录及菜单/快捷键策略，`actions.svelte.ts` 和 `focus.svelte.ts` 管理分发与焦点。菜单、键盘、工具栏共用启用条件和唯一处理器。`actionId` 中的点不能带入 `eventId`。文本输入获得焦点时优先系统撤销。
- macOS / Windows 的 Open Quickly 分别为 `Cmd+Shift+O` / `Ctrl+O`，Stage All 为 `Cmd+Shift+E` / `Ctrl+Shift+A`。书签搜索优先精确匹配，别名重开应聚焦现有窗口。单击引用只浏览历史，明确检出才改变 HEAD。
- `commit-list/CommitList.svelte` 使用游标分页，默认每页 100 条。历史与 `diff-viewer/UnifiedDiff.svelte` 采用等高虚拟行，导航和刷新要保留选中项与滚动锚点。Shiki 交给 `shiki.worker.ts`，图片切换及时释放预览句柄。

- `sidebar/Branches.svelte` 与 `RefTree.svelte` 区分单击浏览与明确检出；`bookmarks/CloneDialog.svelte`、`CloneProgress.svelte` 须脱敏 URL 凭据与错误；`settings/RepoIdentity.svelte` 仅编辑本地三键白名单。
- 未绑定仓库时默认进入 `Bookmarks` 启动台（隐藏空侧栏、保留环境卡），绑定仓库后自动切入 `Working Copy`；左上角仓库摘要唤起 `Open Quickly`；打开与浏览目录优先经 `action_dispatch` 的 `dialog.pick_directory` 调用原生目录选择器（无原生弹窗宿主安全回退路径输入条），并支持通过 `NativeWindowBridge.onDragDrop` 拖入本地目录打开仓库。

覆盖焦点、重复打开与失败恢复。`tests/ui/a-shared.ts` 与 `tests/ui/b.test.ts` 的内存宿主均不覆盖原生窗口和菜单。
