use super::async_ops::DesktopAsyncOperationRegistry;
use super::state::{DEFAULT_WINDOW_OPACITY_PERCENT, DesktopOverlay};

#[derive(Debug, Clone)]
pub struct DesktopViewState {
    pub overlay: DesktopOverlay,
    pub hub_project_open: bool,
    pub startup_overlay_forced: bool,
    pub window_opacity_percent: i32,
    pub next_prompt_enabled: bool,
    pub artifact_selected_index: usize,
    pub local_search_text: String,
    pub session_search_text: String,
    pub session_search_include_archived: bool,
    pub async_operations: DesktopAsyncOperationRegistry,
}

impl Default for DesktopViewState {
    fn default() -> Self {
        Self {
            overlay: DesktopOverlay::None,
            hub_project_open: false,
            startup_overlay_forced: false,
            window_opacity_percent: DEFAULT_WINDOW_OPACITY_PERCENT,
            next_prompt_enabled: true,
            artifact_selected_index: 0,
            local_search_text: String::new(),
            session_search_text: String::new(),
            session_search_include_archived: false,
            async_operations: DesktopAsyncOperationRegistry::default(),
        }
    }
}
