use gpui_kit::{App, KeyBinding};

gpui_kit::actions!(
    explorer,
    [
        ToggleSidebar,
        ToggleRightPanel,
        ToggleStatusBar,
        ToggleBottomPanel,
        ToggleSplitHorizontal,
        ToggleSplitVertical,
        ToggleExplorerQuickAccess,
        ToggleExplorerThisPc,
        NewTab,
        CloseTab,
        GoBack,
        GoForward,
        GoUp,
        Refresh,
        FocusSearch,
        OpenCommandPalette,
        ToggleHiddenFiles,
        Quit,
    ]
);

pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-alt-b", ToggleRightPanel, None),
        KeyBinding::new("ctrl-j", ToggleBottomPanel, None),
        KeyBinding::new("ctrl-\\", ToggleSplitHorizontal, None),
        KeyBinding::new("ctrl-shift-\\", ToggleSplitVertical, None),
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("alt-left", GoBack, None),
        KeyBinding::new("alt-right", GoForward, None),
        KeyBinding::new("alt-up", GoUp, None),
        KeyBinding::new("f5", Refresh, None),
        KeyBinding::new("ctrl-p", FocusSearch, None),
        KeyBinding::new("ctrl-shift-p", OpenCommandPalette, None),
        KeyBinding::new("f1", OpenCommandPalette, None),
        KeyBinding::new("ctrl-h", ToggleHiddenFiles, None),
        KeyBinding::new("ctrl-q", Quit, None),
    ]);
}
