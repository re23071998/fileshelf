use gpui_kit::{App, KeyBinding};

gpui_kit::actions!(
    explorer,
    [
        ToggleSidebar,
        ToggleBottomPanel,
        ToggleSplitPane,
        NewTab,
        CloseTab,
        GoBack,
        GoForward,
        GoUp,
        Refresh,
        FocusAddressBar,
        OpenCommandPalette,
        ToggleHiddenFiles,
        Quit,
    ]
);

pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-j", ToggleBottomPanel, None),
        KeyBinding::new("ctrl-\\", ToggleSplitPane, None),
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("alt-left", GoBack, None),
        KeyBinding::new("alt-right", GoForward, None),
        KeyBinding::new("alt-up", GoUp, None),
        KeyBinding::new("f5", Refresh, None),
        KeyBinding::new("ctrl-l", FocusAddressBar, None),
        KeyBinding::new("ctrl-shift-p", OpenCommandPalette, None),
        KeyBinding::new("f1", OpenCommandPalette, None),
        KeyBinding::new("ctrl-h", ToggleHiddenFiles, None),
        KeyBinding::new("ctrl-q", Quit, None),
    ]);
}
