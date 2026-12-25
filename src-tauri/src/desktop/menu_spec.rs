use super::*;

/// 原生菜单条目类型（严格区分系统原生编辑/窗口预设项、自定义动作项、可勾选动作项、分隔线与嵌套子菜单）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NativeMenuEntryKind {
    Action,
    CheckableAction { default_checked: bool },
    PredefinedUndo,
    PredefinedRedo,
    PredefinedCut,
    PredefinedCopy,
    PredefinedPaste,
    PredefinedSelectAll,
    PredefinedMinimize,
    PredefinedCloseWindow,
    PredefinedQuit,
    Separator,
    Submenu(NativeMenuGroup),
}

/// 原生菜单单项定义（与 `tests/fixtures/contracts/actions-expected.json` 43 项动作目录同源）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMenuEntry {
    pub id: Option<String>,
    pub title: String,
    pub enabled: bool,
    pub accelerator: Option<String>,
    pub kind: NativeMenuEntryKind,
}

/// 原生子菜单分组定义
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMenuGroup {
    pub title: String,
    pub entries: Vec<NativeMenuEntry>,
}

/// 跨平台原生菜单完整规范（按运行时 `PlatformTarget` 区分 macOS / Windows 菜单树，零平台 `#[cfg]` 分支）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMenuSpec {
    pub target: crate::platform::PlatformTarget,
    pub groups: Vec<NativeMenuGroup>,
}

impl NativeMenuSpec {
    /// 递归收集菜单规范中的全部动作 ID（保持顺序，供双端菜单契约测试校验）
    pub fn collect_action_ids(&self) -> Vec<String> {
        fn collect_group(group: &NativeMenuGroup, out: &mut Vec<String>) {
            for entry in &group.entries {
                if let Some(ref id) = entry.id {
                    out.push(id.clone());
                }
                if let NativeMenuEntryKind::Submenu(ref sub) = entry.kind {
                    collect_group(sub, out);
                }
            }
        }
        let mut ids = Vec::new();
        for group in &self.groups {
            collect_group(group, &mut ids);
        }
        ids
    }
}

pub(crate) fn menu_action_item(
    id: &str,
    title: &str,
    enabled: bool,
    accelerator: Option<&str>,
) -> NativeMenuEntry {
    NativeMenuEntry {
        id: Some(id.to_string()),
        title: title.to_string(),
        enabled,
        accelerator: accelerator.map(ToString::to_string),
        kind: NativeMenuEntryKind::Action,
    }
}

pub(crate) fn menu_check_item(
    id: &str,
    title: &str,
    enabled: bool,
    default_checked: bool,
    accelerator: Option<&str>,
) -> NativeMenuEntry {
    NativeMenuEntry {
        id: Some(id.to_string()),
        title: title.to_string(),
        enabled,
        accelerator: accelerator.map(ToString::to_string),
        kind: NativeMenuEntryKind::CheckableAction { default_checked },
    }
}

pub(crate) fn menu_predefined_item(
    id: &str,
    title: &str,
    accelerator: Option<&str>,
    kind: NativeMenuEntryKind,
) -> NativeMenuEntry {
    NativeMenuEntry {
        id: Some(id.to_string()),
        title: title.to_string(),
        enabled: true,
        accelerator: accelerator.map(ToString::to_string),
        kind,
    }
}

pub(crate) fn menu_separator() -> NativeMenuEntry {
    NativeMenuEntry {
        id: None,
        title: String::new(),
        enabled: true,
        accelerator: None,
        kind: NativeMenuEntryKind::Separator,
    }
}

/// 按目标桌面平台构建完整原生菜单树（严格覆盖 `actions-expected.json` 全部 43 项动作；未交付波次项置灰禁用）
pub fn build_native_menu_spec(target: crate::platform::PlatformTarget) -> NativeMenuSpec {
    let is_mac = matches!(target, crate::platform::PlatformTarget::MacOs);
    let mut groups = Vec::with_capacity(9);

    if is_mac {
        groups.push(NativeMenuGroup {
            title: "Turret".to_string(),
            entries: vec![
                menu_action_item("app.about", "About Turret", true, None),
                menu_separator(),
                menu_action_item("app.settings", "Settings...", true, Some("Cmd+Comma")),
                menu_separator(),
                menu_predefined_item(
                    "app.quit",
                    "Quit Turret",
                    Some("Cmd+Q"),
                    NativeMenuEntryKind::PredefinedQuit,
                ),
            ],
        });
    }

    let mut file_entries = vec![
        menu_action_item(
            "repo.open_quickly",
            "Open Quickly...",
            true,
            Some(if is_mac { "Cmd+Shift+O" } else { "Ctrl+O" }),
        ),
        menu_action_item(
            "file.open_repo",
            "Open Repository...",
            true,
            Some(if is_mac { "Cmd+O" } else { "Ctrl+Shift+O" }),
        ),
        menu_action_item(
            "file.clone_repo",
            "Clone Repository...",
            true,
            Some(if is_mac {
                "Cmd+Shift+N"
            } else {
                "Ctrl+Shift+N"
            }),
        ),
        menu_action_item(
            "file.init_repo",
            "New Local Repository...",
            false,
            Some(if is_mac { "Cmd+Alt+N" } else { "Ctrl+Alt+N" }),
        ),
    ];
    if !is_mac {
        file_entries.push(menu_separator());
        file_entries.push(menu_action_item(
            "app.settings",
            "Settings...",
            true,
            Some("Ctrl+Comma"),
        ));
    }
    file_entries.push(menu_separator());
    file_entries.push(menu_predefined_item(
        "file.close_window",
        "Close Window",
        Some(if is_mac { "Cmd+W" } else { "Ctrl+W" }),
        NativeMenuEntryKind::PredefinedCloseWindow,
    ));
    if !is_mac {
        file_entries.push(menu_predefined_item(
            "app.quit",
            "Exit",
            Some("Alt+F4"),
            NativeMenuEntryKind::PredefinedQuit,
        ));
    }
    groups.push(NativeMenuGroup {
        title: "File".to_string(),
        entries: file_entries,
    });

    groups.push(NativeMenuGroup {
        title: "Edit".to_string(),
        entries: vec![
            menu_predefined_item(
                "edit.undo",
                "Undo",
                Some(if is_mac { "Cmd+Z" } else { "Ctrl+Z" }),
                NativeMenuEntryKind::PredefinedUndo,
            ),
            menu_predefined_item(
                "edit.redo",
                "Redo",
                Some(if is_mac { "Cmd+Shift+Z" } else { "Ctrl+Y" }),
                NativeMenuEntryKind::PredefinedRedo,
            ),
            menu_separator(),
            menu_predefined_item(
                "edit.cut",
                "Cut",
                Some(if is_mac { "Cmd+X" } else { "Ctrl+X" }),
                NativeMenuEntryKind::PredefinedCut,
            ),
            menu_predefined_item(
                "edit.copy",
                "Copy",
                Some(if is_mac { "Cmd+C" } else { "Ctrl+C" }),
                NativeMenuEntryKind::PredefinedCopy,
            ),
            menu_predefined_item(
                "edit.paste",
                "Paste",
                Some(if is_mac { "Cmd+V" } else { "Ctrl+V" }),
                NativeMenuEntryKind::PredefinedPaste,
            ),
            menu_predefined_item(
                "edit.select_all",
                "Select All",
                Some(if is_mac { "Cmd+A" } else { "Ctrl+A" }),
                NativeMenuEntryKind::PredefinedSelectAll,
            ),
        ],
    });

    let diff_submenu = NativeMenuGroup {
        title: "Diff".to_string(),
        entries: vec![
            menu_check_item(
                "view.diff_unified",
                "Unified",
                true,
                true,
                Some(if is_mac { "Cmd+Alt+1" } else { "Ctrl+Alt+1" }),
            ),
            menu_check_item(
                "view.diff_split",
                "Split",
                false,
                false,
                Some(if is_mac { "Cmd+Alt+2" } else { "Ctrl+Alt+2" }),
            ),
            menu_separator(),
            menu_check_item(
                "view.ignore_whitespace",
                "Ignore Whitespace",
                true,
                false,
                Some(if is_mac { "Cmd+Alt+W" } else { "Ctrl+Alt+W" }),
            ),
        ],
    };

    groups.push(NativeMenuGroup {
        title: "View".to_string(),
        entries: vec![
            menu_check_item(
                "view.working_copy",
                "Working Copy",
                true,
                true,
                Some(if is_mac { "Cmd+1" } else { "Ctrl+1" }),
            ),
            menu_check_item(
                "view.history",
                "History",
                false,
                false,
                Some(if is_mac { "Cmd+2" } else { "Ctrl+2" }),
            ),
            menu_check_item(
                "view.stashes",
                "Stashes",
                false,
                false,
                Some(if is_mac { "Cmd+3" } else { "Ctrl+3" }),
            ),
            menu_separator(),
            NativeMenuEntry {
                id: None,
                title: "Diff".to_string(),
                enabled: true,
                accelerator: None,
                kind: NativeMenuEntryKind::Submenu(diff_submenu),
            },
            menu_separator(),
            menu_check_item(
                "view.toggle_sidebar",
                "Toggle Sidebar",
                true,
                true,
                Some(if is_mac { "Cmd+Alt+S" } else { "Ctrl+Alt+S" }),
            ),
            menu_action_item(
                "app.quick_actions",
                "Quick Actions...",
                false,
                Some(if is_mac { "Cmd+Shift+A" } else { "Alt+Shift+A" }),
            ),
        ],
    });

    groups.push(NativeMenuGroup {
        title: "Repository".to_string(),
        entries: vec![
            menu_action_item(
                "working_copy.stage_all",
                "Stage All",
                true,
                Some(if is_mac {
                    "Cmd+Shift+E"
                } else {
                    "Ctrl+Shift+A"
                }),
            ),
            menu_action_item(
                "working_copy.unstage_all",
                "Unstage All",
                true,
                Some(if is_mac {
                    "Cmd+Shift+U"
                } else {
                    "Ctrl+Shift+U"
                }),
            ),
            // Space 仅在文件列表焦点生效，绝不注册全局菜单加速器以免抢占文本输入空格键
            menu_action_item(
                "working_copy.toggle_stage_selected",
                "Stage / Unstage Selected",
                true,
                None,
            ),
            menu_separator(),
            menu_action_item(
                "repo.refresh",
                "Refresh",
                true,
                Some(if is_mac { "Cmd+R" } else { "F5" }),
            ),
            menu_action_item(
                "repo.commit",
                "Commit",
                true,
                Some(if is_mac { "Cmd+Enter" } else { "Ctrl+Enter" }),
            ),
            menu_action_item(
                "composer.ai_generate",
                "Generate Commit Message with AI",
                true,
                Some(if is_mac {
                    "Cmd+Shift+G"
                } else {
                    "Ctrl+Shift+G"
                }),
            ),
            menu_check_item(
                "repo.amend_toggle",
                "Amend Last Commit",
                false,
                false,
                Some(if is_mac {
                    "Cmd+Shift+M"
                } else {
                    "Ctrl+Shift+M"
                }),
            ),
            menu_action_item(
                "repo.stash_save",
                "Save Stash...",
                false,
                Some(if is_mac {
                    "Cmd+Shift+S"
                } else {
                    "Ctrl+Shift+S"
                }),
            ),
            menu_separator(),
            menu_action_item("repo.operation_continue", "Continue Operation", true, None),
            menu_action_item("repo.operation_skip", "Skip Current Step", true, None),
            menu_action_item("repo.operation_abort", "Abort Operation", true, None),
        ],
    });

    groups.push(NativeMenuGroup {
        title: "Branch".to_string(),
        entries: vec![
            menu_action_item(
                "branch.new",
                "New Branch...",
                false,
                Some(if is_mac { "Cmd+B" } else { "Ctrl+B" }),
            ),
            menu_action_item(
                "branch.checkout",
                "Checkout...",
                false,
                Some(if is_mac {
                    "Cmd+Shift+B"
                } else {
                    "Ctrl+Shift+B"
                }),
            ),
            menu_separator(),
            menu_action_item(
                "tag.new",
                "New Tag...",
                false,
                Some(if is_mac { "Cmd+T" } else { "Ctrl+T" }),
            ),
        ],
    });

    groups.push(NativeMenuGroup {
        title: "Remote".to_string(),
        entries: vec![
            menu_action_item(
                "remote.fetch",
                "Fetch",
                false,
                Some(if is_mac { "Cmd+Alt+F" } else { "Ctrl+Alt+F" }),
            ),
            menu_action_item(
                "remote.pull",
                "Pull...",
                false,
                Some(if is_mac {
                    "Cmd+Shift+L"
                } else {
                    "Ctrl+Shift+L"
                }),
            ),
            menu_action_item(
                "remote.push",
                "Push...",
                false,
                Some(if is_mac {
                    "Cmd+Shift+P"
                } else {
                    "Ctrl+Shift+P"
                }),
            ),
            menu_separator(),
            menu_action_item("remote.manage", "Manage Remotes...", false, None),
        ],
    });

    groups.push(NativeMenuGroup {
        title: "Window".to_string(),
        entries: vec![
            menu_predefined_item(
                "window.minimize",
                "Minimize",
                if is_mac { Some("Cmd+M") } else { None },
                NativeMenuEntryKind::PredefinedMinimize,
            ),
            menu_action_item(
                "window.bookmarks",
                "Bookmarks",
                true,
                Some(if is_mac { "Cmd+0" } else { "Ctrl+0" }),
            ),
        ],
    });

    let mut help_entries = vec![menu_action_item(
        "help.documentation",
        "Turret Documentation",
        true,
        None,
    )];
    if !is_mac {
        help_entries.push(menu_separator());
        help_entries.push(menu_action_item("app.about", "About Turret", true, None));
    }
    groups.push(NativeMenuGroup {
        title: "Help".to_string(),
        entries: help_entries,
    });

    NativeMenuSpec { target, groups }
}
